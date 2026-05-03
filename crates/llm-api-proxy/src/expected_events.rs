// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Expected Event Extraction from LLM Responses.
//!
//! This module provides utilities for extracting tool_use blocks from LLM responses
//! (both OpenAI and Anthropic formats) and converting them to `ExpectedEvent` records.
//! It handles both streaming and non-streaming responses.
//!
//! # Streaming Tool Call Accumulation
//!
//! In streaming responses, tool calls arrive in fragments:
//! - OpenAI: `tool_calls[].function.name` and `tool_calls[].function.arguments` come
//!   in separate delta chunks, with arguments often split across multiple chunks
//! - Anthropic: `content_block_start` provides the ID and name, followed by
//!   `content_block_delta` chunks with `input_json_delta` fragments
//!
//! The [`StreamingToolCallAccumulator`] handles this complexity by buffering
//! partial tool calls until they are complete.
//!
//! # Example
//!
//! ```rust,ignore
//! use llm_api_proxy::expected_events::StreamingToolCallAccumulator;
//!
//! let mut accumulator = StreamingToolCallAccumulator::new();
//!
//! // Process streaming chunks
//! for chunk in stream {
//!     let completed_events = accumulator.process_openai_chunk(&chunk);
//!     for event in completed_events {
//!         // Handle completed expected events
//!         timeline.push_event(event);
//!     }
//! }
//! ```

use ah_core::expected_events::{ApiFormat, ExpectedEvent};
use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;
use std::collections::HashMap;

/// State machine for accumulating streaming tool calls.
///
/// Both OpenAI and Anthropic send tool calls in fragments during streaming.
/// This accumulator buffers partial tool calls and emits complete
/// `ExpectedEvent` records when all required data has arrived.
#[derive(Debug, Default)]
pub struct StreamingToolCallAccumulator {
    /// Partial tool calls being accumulated, keyed by tool call ID
    partial_calls: HashMap<String, PartialToolCall>,
    /// Counter for generating sequential event indices
    event_index: usize,
}

/// Partial tool call being accumulated from streaming fragments.
#[derive(Debug, Clone)]
struct PartialToolCall {
    /// Tool call ID (e.g., "toolu_123" for Anthropic, "call_123" for OpenAI)
    id: String,
    /// Tool name (may arrive separately from arguments)
    name: Option<String>,
    /// Accumulated JSON arguments string
    arguments: String,
    /// Whether this call is complete (has both name and valid JSON args)
    is_complete: bool,
}

impl PartialToolCall {
    fn new(id: String) -> Self {
        Self {
            id,
            name: None,
            arguments: String::new(),
            is_complete: false,
        }
    }

    /// Check if the tool call has all required data.
    fn is_ready(&self) -> bool {
        if self.name.is_none() {
            return false;
        }

        // Check if arguments form valid JSON (or are empty)
        if self.arguments.is_empty() {
            return true; // Empty args are valid (tool takes no parameters)
        }

        serde_json::from_str::<serde_json::Value>(&self.arguments).is_ok()
    }
}

impl StreamingToolCallAccumulator {
    /// Create a new accumulator.
    pub fn new() -> Self {
        Self {
            partial_calls: HashMap::new(),
            event_index: 0,
        }
    }

    /// Create an accumulator with a starting event index.
    ///
    /// Use this when continuing from a previous session or when
    /// the event index needs to be synchronized with an existing timeline.
    pub fn with_start_index(start_index: usize) -> Self {
        Self {
            partial_calls: HashMap::new(),
            event_index: start_index,
        }
    }

    /// Get the current event index.
    pub fn current_index(&self) -> usize {
        self.event_index
    }

    /// Process an OpenAI streaming chunk, returning any completed tool calls.
    ///
    /// OpenAI tool calls in streaming responses have this structure:
    /// - First chunk: `tool_calls[i].id`, `tool_calls[i].function.name`
    /// - Subsequent chunks: `tool_calls[i].function.arguments` (partial JSON)
    ///
    /// # Arguments
    ///
    /// * `chunk` - The streaming response chunk from OpenAI
    ///
    /// # Returns
    ///
    /// Vector of completed `ExpectedEvent` records. May be empty if the chunk
    /// doesn't complete any tool calls.
    pub fn process_openai_chunk(
        &mut self,
        chunk: &openai::CreateChatCompletionStreamResponse,
    ) -> Vec<ExpectedEvent> {
        // Process each choice's delta
        for choice in &chunk.choices {
            if let Some(tool_calls) = &choice.delta.tool_calls {
                for tool_call_chunk in tool_calls {
                    // OpenAI uses index-based tracking; ID comes in first chunk only.
                    // We use index as the key until we get the real ID.
                    let index_key = format!("openai_idx_{}", tool_call_chunk.index);

                    // If this chunk has an ID, it's the first chunk for this tool call
                    if let Some(id) = &tool_call_chunk.id {
                        // Create new partial with the real ID, keyed by index
                        let partial = self
                            .partial_calls
                            .entry(index_key.clone())
                            .or_insert_with(|| PartialToolCall::new(id.clone()));
                        partial.id = id.clone(); // Update ID in case it was created earlier
                    }

                    // Get the partial for this index (must exist if we've seen first chunk)
                    if let Some(partial) = self.partial_calls.get_mut(&index_key) {
                        // Update with new data
                        if let Some(function) = &tool_call_chunk.function {
                            if let Some(name) = &function.name {
                                partial.name = Some(name.clone());
                            }
                            if let Some(args) = &function.arguments {
                                partial.arguments.push_str(args);
                            }
                        }

                        // Check if complete - collect data for event creation
                        if !partial.arguments.is_empty()
                            && partial.is_ready()
                            && !partial.is_complete
                        {
                            partial.is_complete = true;
                        }
                    } else if tool_call_chunk.id.is_none() {
                        // This is a continuation chunk but we don't have the partial yet
                        // This shouldn't happen in normal operation, but handle gracefully
                        let partial = self.partial_calls.entry(index_key).or_insert_with(|| {
                            PartialToolCall::new(format!("unknown_{}", tool_call_chunk.index))
                        });

                        if let Some(function) = &tool_call_chunk.function {
                            if let Some(args) = &function.arguments {
                                partial.arguments.push_str(args);
                            }
                        }
                    }
                }
            }

            // Check for finish_reason indicating tool calls are done
            if matches!(choice.finish_reason, Some(openai::FinishReason::ToolCalls)) {
                // Mark any remaining partial calls as complete
                for partial in self.partial_calls.values_mut() {
                    if !partial.is_complete && partial.name.is_some() {
                        partial.is_complete = true;
                    }
                }
            }
        }

        // Create events from completed partial calls
        self.collect_completed_events(ApiFormat::OpenAi)
    }

    /// Collect all completed partial calls into ExpectedEvents.
    fn collect_completed_events(&mut self, format: ApiFormat) -> Vec<ExpectedEvent> {
        let mut completed = Vec::new();

        // Collect the data we need from completed partials
        let partials_to_convert: Vec<_> = self
            .partial_calls
            .values()
            .filter(|p| p.is_complete)
            .map(|p| (p.id.clone(), p.name.clone(), p.arguments.clone()))
            .collect();

        for (id, name, arguments) in partials_to_convert {
            let args: serde_json::Value = if arguments.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str(&arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_raw": arguments}))
            };

            let event = ExpectedEvent::new(
                id,
                self.event_index,
                name.unwrap_or_else(|| "unknown".to_string()),
                args,
                format,
            );

            self.event_index += 1;
            completed.push(event);
        }

        // Remove completed partials
        self.partial_calls.retain(|_, p| !p.is_complete);

        completed
    }

    /// Process an Anthropic streaming event, returning any completed tool calls.
    ///
    /// Anthropic tool use in streaming has this structure:
    /// - `content_block_start`: Provides `id`, `name`, and empty `input: {}`
    /// - `content_block_delta` with `input_json_delta`: Partial JSON fragments
    /// - `content_block_stop`: Indicates the block is complete
    ///
    /// # Arguments
    ///
    /// * `event` - The streaming event from Anthropic
    ///
    /// # Returns
    ///
    /// Vector of completed `ExpectedEvent` records. May be empty if the event
    /// doesn't complete any tool calls.
    pub fn process_anthropic_event(
        &mut self,
        event: &anthropic::StreamEvent,
    ) -> Vec<ExpectedEvent> {
        match event {
            anthropic::StreamEvent::ContentBlockStart {
                content_block: anthropic::ContentBlock::ToolUse { id, name, input },
                ..
            } => {
                // Process tool use block
                let mut partial = PartialToolCall::new(id.clone());
                partial.name = Some(name.clone());

                // In streaming mode, the initial input in ContentBlockStart is typically
                // empty `{}`. The actual input arrives via InputJsonDelta in subsequent
                // ContentBlockDelta events. Only store initial input if it has actual data.
                if !input.is_null() && input.as_object().map(|o| !o.is_empty()).unwrap_or(true) {
                    partial.arguments = serde_json::to_string(input).unwrap_or_default();
                }

                self.partial_calls.insert(id.clone(), partial);
            }

            anthropic::StreamEvent::ContentBlockDelta {
                delta: anthropic::ContentBlockDelta::InputJsonDelta { partial_json },
                index,
            } => {
                // Find the tool call for this index
                // Note: We need to track index -> id mapping for Anthropic
                // For now, find the most recently added incomplete call
                if let Some(partial) = self.partial_calls.values_mut().find(|p| !p.is_complete) {
                    partial.arguments.push_str(partial_json);
                } else {
                    // Create a placeholder if needed
                    let id = format!("anthropic_block_{}", index);
                    let entry = self
                        .partial_calls
                        .entry(id.clone())
                        .or_insert_with(|| PartialToolCall::new(id));
                    entry.arguments.push_str(partial_json);
                }
            }

            anthropic::StreamEvent::ContentBlockStop { index: _ } => {
                // Find and complete the tool call for this index
                // For simplicity, complete any ready partial calls
                for partial in self.partial_calls.values_mut() {
                    if !partial.is_complete && partial.is_ready() {
                        partial.is_complete = true;
                    }
                }
            }

            anthropic::StreamEvent::MessageStop => {
                // Finalize all remaining partial calls
                for partial in self.partial_calls.values_mut() {
                    if !partial.is_complete && partial.name.is_some() {
                        partial.is_complete = true;
                    }
                }
            }

            // Other event types don't contain tool call data
            _ => {}
        }

        // Create events from completed partial calls
        self.collect_completed_events(ApiFormat::Anthropic)
    }

    /// Clear all accumulated state.
    ///
    /// Call this when starting a new response or after an error.
    pub fn reset(&mut self) {
        self.partial_calls.clear();
    }

    /// Clear accumulated state and reset the event index.
    pub fn reset_full(&mut self) {
        self.partial_calls.clear();
        self.event_index = 0;
    }
}

/// Extract tool calls from a complete (non-streaming) OpenAI response.
///
/// This function processes a full OpenAI Chat Completion response and
/// extracts all tool calls as `ExpectedEvent` records.
///
/// # Arguments
///
/// * `response` - The complete OpenAI response
/// * `start_index` - Starting index for the events
///
/// # Returns
///
/// Vector of `ExpectedEvent` records, one for each tool call in the response.
pub fn extract_openai_complete(
    response: &openai::CreateChatCompletionResponse,
    start_index: usize,
) -> Vec<ExpectedEvent> {
    let mut events = Vec::new();
    let mut index = start_index;

    for choice in &response.choices {
        if let Some(tool_calls) = &choice.message.tool_calls {
            for tool_call in tool_calls {
                let args: serde_json::Value = serde_json::from_str(&tool_call.function.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_raw": tool_call.function.arguments}));

                let event = ExpectedEvent::new(
                    tool_call.id.clone(),
                    index,
                    tool_call.function.name.clone(),
                    args,
                    ApiFormat::OpenAi,
                );

                events.push(event);
                index += 1;
            }
        }
    }

    events
}

/// Extract tool calls from OpenAI Chat Completions SSE data.
///
/// Streaming chat completion tool calls arrive as `chat.completion.chunk`
/// frames where the call ID, function name, and function argument JSON may be
/// split across multiple `data:` records.
pub fn extract_openai_streaming_sse(sse_data: &str, start_index: usize) -> Vec<ExpectedEvent> {
    let mut accumulator = StreamingToolCallAccumulator::with_start_index(start_index);
    let mut events = Vec::new();

    for line in sse_data.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }

        let Ok(chunk) = serde_json::from_str::<openai::CreateChatCompletionStreamResponse>(data)
        else {
            continue;
        };
        events.extend(accumulator.process_openai_chunk(&chunk));
    }

    events
}

/// Extract tool calls from a complete (non-streaming) Anthropic response.
///
/// This function processes a full Anthropic Messages response and
/// extracts all tool_use blocks as `ExpectedEvent` records.
///
/// # Arguments
///
/// * `response` - The complete Anthropic response
/// * `start_index` - Starting index for the events
///
/// # Returns
///
/// Vector of `ExpectedEvent` records, one for each tool_use in the response.
pub fn extract_anthropic_complete(
    response: &anthropic::CreateMessageResponse,
    start_index: usize,
) -> Vec<ExpectedEvent> {
    let mut events = Vec::new();
    let mut index = start_index;

    for block in &response.content {
        if let anthropic::ContentBlock::ToolUse { id, name, input } = block {
            let event = ExpectedEvent::new(
                id.clone(),
                index,
                name.clone(),
                input.clone(),
                ApiFormat::Anthropic,
            );

            events.push(event);
            index += 1;
        }
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Test extracting tool calls from a complete OpenAI response.
    #[test]
    fn test_expected_event_extraction_openai_complete() {
        #[allow(deprecated)]
        let response = openai::CreateChatCompletionResponse {
            id: "chatcmpl-test123".to_string(),
            object: "chat.completion".to_string(),
            created: 1234567890,
            model: "gpt-4o".to_string(),
            choices: vec![openai::ChatChoice {
                index: 0,
                message: openai::ChatCompletionResponseMessage {
                    role: openai::Role::Assistant,
                    content: Some("I'll help you with that.".to_string()),
                    refusal: None,
                    tool_calls: Some(vec![
                        openai::ChatCompletionMessageToolCall {
                            id: "call_abc123".to_string(),
                            r#type: openai::ChatCompletionToolType::Function,
                            function: openai::FunctionCall {
                                name: "read_file".to_string(),
                                arguments: r#"{"path": "src/main.rs"}"#.to_string(),
                            },
                        },
                        openai::ChatCompletionMessageToolCall {
                            id: "call_def456".to_string(),
                            r#type: openai::ChatCompletionToolType::Function,
                            function: openai::FunctionCall {
                                name: "bash".to_string(),
                                arguments: r#"{"command": "cargo build"}"#.to_string(),
                            },
                        },
                    ]),
                    function_call: None,
                    audio: None,
                },
                finish_reason: Some(openai::FinishReason::ToolCalls),
                logprobs: None,
            }],
            usage: Some(openai::CompletionUsage {
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                ..Default::default()
            }),
            system_fingerprint: None,
            service_tier: None,
        };

        let events = extract_openai_complete(&response, 0);

        assert_eq!(events.len(), 2);

        // First tool call
        assert_eq!(events[0].id, "call_abc123");
        assert_eq!(events[0].index, 0);
        assert_eq!(events[0].tool_name, "read_file");
        assert_eq!(events[0].args["path"], "src/main.rs");
        assert_eq!(events[0].source_format, ApiFormat::OpenAi);
        assert!(!events[0].may_modify_fs); // read_file is read-only

        // Second tool call
        assert_eq!(events[1].id, "call_def456");
        assert_eq!(events[1].index, 1);
        assert_eq!(events[1].tool_name, "bash");
        assert_eq!(events[1].args["command"], "cargo build");
        assert!(events[1].may_modify_fs); // bash can modify fs
    }

    /// Test extracting tool calls from a complete Anthropic response.
    #[test]
    fn test_expected_event_extraction_anthropic_complete() {
        let response = anthropic::CreateMessageResponse {
            id: "msg_test789".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            model: "claude-3.5-sonnet-20241022".to_string(),
            content: vec![
                anthropic::ContentBlock::Text {
                    text: "Let me read that file for you.".to_string(),
                },
                anthropic::ContentBlock::ToolUse {
                    id: "toolu_abc".to_string(),
                    name: "read_file".to_string(),
                    input: json!({"path": "config.toml"}),
                },
                anthropic::ContentBlock::ToolUse {
                    id: "toolu_def".to_string(),
                    name: "write_file".to_string(),
                    input: json!({"path": "output.txt", "content": "Hello"}),
                },
            ],
            stop_reason: Some(anthropic::StopReason::ToolUse),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 50,
                output_tokens: 30,
            },
        };

        let events = extract_anthropic_complete(&response, 5);

        assert_eq!(events.len(), 2);

        // First tool use
        assert_eq!(events[0].id, "toolu_abc");
        assert_eq!(events[0].index, 5); // Started from 5
        assert_eq!(events[0].tool_name, "read_file");
        assert_eq!(events[0].args["path"], "config.toml");
        assert_eq!(events[0].source_format, ApiFormat::Anthropic);
        assert!(!events[0].may_modify_fs);

        // Second tool use
        assert_eq!(events[1].id, "toolu_def");
        assert_eq!(events[1].index, 6);
        assert_eq!(events[1].tool_name, "write_file");
        assert_eq!(events[1].args["path"], "output.txt");
        assert!(events[1].may_modify_fs);
    }

    /// Test extracting from response with no tool calls.
    #[test]
    fn test_expected_event_extraction_no_tools() {
        // OpenAI response without tool calls
        #[allow(deprecated)]
        let openai_response = openai::CreateChatCompletionResponse {
            id: "chatcmpl-notools".to_string(),
            object: "chat.completion".to_string(),
            created: 1234567890,
            model: "gpt-4o".to_string(),
            choices: vec![openai::ChatChoice {
                index: 0,
                message: openai::ChatCompletionResponseMessage {
                    role: openai::Role::Assistant,
                    content: Some("I understand, no tools needed.".to_string()),
                    refusal: None,
                    tool_calls: None,
                    function_call: None,
                    audio: None,
                },
                finish_reason: Some(openai::FinishReason::Stop),
                logprobs: None,
            }],
            usage: None,
            system_fingerprint: None,
            service_tier: None,
        };

        let events = extract_openai_complete(&openai_response, 0);
        assert!(events.is_empty());

        // Anthropic response without tool use
        let anthropic_response = anthropic::CreateMessageResponse {
            id: "msg_notools".to_string(),
            type_: "message".to_string(),
            role: anthropic::Role::Assistant,
            model: "claude-3.5-sonnet-20241022".to_string(),
            content: vec![anthropic::ContentBlock::Text {
                text: "Just a text response.".to_string(),
            }],
            stop_reason: Some(anthropic::StopReason::EndTurn),
            stop_sequence: None,
            usage: anthropic::Usage {
                input_tokens: 10,
                output_tokens: 5,
            },
        };

        let events = extract_anthropic_complete(&anthropic_response, 0);
        assert!(events.is_empty());
    }

    /// Test streaming accumulator with OpenAI chunks.
    #[test]
    fn test_expected_event_extraction_openai_streaming() {
        let mut accumulator = StreamingToolCallAccumulator::new();

        // Simulate OpenAI streaming chunks for a tool call
        // First chunk: ID and name
        #[allow(deprecated)]
        let chunk1 = openai::CreateChatCompletionStreamResponse {
            id: "chatcmpl-stream1".to_string(),
            object: "chat.completion.chunk".to_string(),
            created: 1234567890,
            model: "gpt-4o".to_string(),
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: openai::ChatCompletionStreamResponseDelta {
                    role: Some(openai::Role::Assistant),
                    content: None,
                    function_call: None,
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCallChunk {
                        index: 0,
                        id: Some("call_stream123".to_string()),
                        r#type: Some(openai::ChatCompletionToolType::Function),
                        function: Some(openai::FunctionCallStream {
                            name: Some("read_file".to_string()),
                            arguments: Some("{\"path\":".to_string()),
                        }),
                    }]),
                    refusal: None,
                },
                finish_reason: None,
                logprobs: None,
            }],
            usage: None,
            system_fingerprint: None,
            service_tier: None,
        };

        let events1 = accumulator.process_openai_chunk(&chunk1);
        assert!(events1.is_empty()); // Not complete yet

        // Second chunk: rest of arguments
        #[allow(deprecated)]
        let chunk2 = openai::CreateChatCompletionStreamResponse {
            id: "chatcmpl-stream1".to_string(),
            object: "chat.completion.chunk".to_string(),
            created: 1234567890,
            model: "gpt-4o".to_string(),
            choices: vec![openai::ChatChoiceStream {
                index: 0,
                delta: openai::ChatCompletionStreamResponseDelta {
                    role: None,
                    content: None,
                    function_call: None,
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCallChunk {
                        index: 0,
                        id: None,
                        r#type: None,
                        function: Some(openai::FunctionCallStream {
                            name: None,
                            arguments: Some("\"main.rs\"}".to_string()),
                        }),
                    }]),
                    refusal: None,
                },
                finish_reason: None,
                logprobs: None,
            }],
            usage: None,
            system_fingerprint: None,
            service_tier: None,
        };

        let events2 = accumulator.process_openai_chunk(&chunk2);
        assert_eq!(events2.len(), 1);

        let event = &events2[0];
        assert_eq!(event.id, "call_stream123");
        assert_eq!(event.tool_name, "read_file");
        assert_eq!(event.args["path"], "main.rs");
        assert_eq!(event.source_format, ApiFormat::OpenAi);
    }

    /// Test extracting OpenAI chat-completion tool calls from SSE frames.
    #[test]
    fn test_expected_event_extraction_openai_streaming_sse() {
        let sse_data = r#"data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","content":null},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_stream_sse","type":"function","function":{"name":"write_file","arguments":""}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"test.txt\","}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"content\":\"hello\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;

        let events = extract_openai_streaming_sse(sse_data, 0);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, "call_stream_sse");
        assert_eq!(events[0].tool_name, "write_file");
        assert_eq!(events[0].args["path"], "test.txt");
        assert_eq!(events[0].args["content"], "hello");
        assert_eq!(events[0].source_format, ApiFormat::OpenAi);
    }

    /// Test extracting multiple OpenAI chat-completion tool calls from SSE frames.
    #[test]
    fn test_expected_event_extraction_openai_streaming_sse_multiple_tools() {
        let sse_data = r#"data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_shell","type":"function","function":{"name":"run_shell_command","arguments":""}},{"index":1,"id":"call_grep","type":"function","function":{"name":"grep_search","arguments":""}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"command\":\"cargo test\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"pattern\":\"TODO\",\"path\":\"src\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;

        let events = extract_openai_streaming_sse(sse_data, 7);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, "call_shell");
        assert_eq!(events[0].index, 7);
        assert_eq!(events[0].tool_name, "run_shell_command");
        assert_eq!(events[0].args["command"], "cargo test");
        assert!(events[0].may_modify_fs);
        assert_eq!(events[1].id, "call_grep");
        assert_eq!(events[1].index, 8);
        assert_eq!(events[1].tool_name, "grep_search");
        assert_eq!(events[1].args["pattern"], "TODO");
        assert!(!events[1].may_modify_fs);
    }

    /// Test streaming accumulator with Anthropic events.
    #[test]
    fn test_expected_event_extraction_anthropic_streaming() {
        let mut accumulator = StreamingToolCallAccumulator::new();

        // ContentBlockStart with tool use
        let event1 = anthropic::StreamEvent::ContentBlockStart {
            index: 0,
            content_block: anthropic::ContentBlock::ToolUse {
                id: "toolu_stream456".to_string(),
                name: "bash".to_string(),
                input: json!({}),
            },
        };

        let events1 = accumulator.process_anthropic_event(&event1);
        assert!(events1.is_empty()); // Tool use started but args not complete

        // ContentBlockDelta with partial JSON
        let event2 = anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::InputJsonDelta {
                partial_json: "{\"command\":".to_string(),
            },
        };

        let events2 = accumulator.process_anthropic_event(&event2);
        assert!(events2.is_empty()); // Still incomplete

        // More delta
        let event3 = anthropic::StreamEvent::ContentBlockDelta {
            index: 0,
            delta: anthropic::ContentBlockDelta::InputJsonDelta {
                partial_json: "\"ls -la\"}".to_string(),
            },
        };

        let events3 = accumulator.process_anthropic_event(&event3);
        assert!(events3.is_empty()); // Need ContentBlockStop

        // ContentBlockStop
        let event4 = anthropic::StreamEvent::ContentBlockStop { index: 0 };

        let events4 = accumulator.process_anthropic_event(&event4);
        assert_eq!(events4.len(), 1);

        let event = &events4[0];
        assert_eq!(event.id, "toolu_stream456");
        assert_eq!(event.tool_name, "bash");
        assert_eq!(event.args["command"], "ls -la");
        assert_eq!(event.source_format, ApiFormat::Anthropic);
    }

    /// Test accumulator reset.
    #[test]
    fn test_streaming_accumulator_reset() {
        let mut accumulator = StreamingToolCallAccumulator::with_start_index(10);

        // Add some partial data
        let event = anthropic::StreamEvent::ContentBlockStart {
            index: 0,
            content_block: anthropic::ContentBlock::ToolUse {
                id: "toolu_reset".to_string(),
                name: "test".to_string(),
                input: json!({}),
            },
        };
        accumulator.process_anthropic_event(&event);

        assert_eq!(accumulator.current_index(), 10);

        // Reset keeps index
        accumulator.reset();
        assert_eq!(accumulator.current_index(), 10);

        // Full reset clears index
        accumulator.reset_full();
        assert_eq!(accumulator.current_index(), 0);
    }

    /// Test multiple tool calls in same response.
    #[test]
    fn test_multiple_tool_calls_streaming() {
        let mut accumulator = StreamingToolCallAccumulator::new();

        // First tool use
        let event1 = anthropic::StreamEvent::ContentBlockStart {
            index: 0,
            content_block: anthropic::ContentBlock::ToolUse {
                id: "toolu_1".to_string(),
                name: "read_file".to_string(),
                input: json!({"path": "a.rs"}),
            },
        };
        accumulator.process_anthropic_event(&event1);

        let stop1 = anthropic::StreamEvent::ContentBlockStop { index: 0 };
        let events1 = accumulator.process_anthropic_event(&stop1);
        assert_eq!(events1.len(), 1);
        assert_eq!(events1[0].index, 0);

        // Second tool use
        let event2 = anthropic::StreamEvent::ContentBlockStart {
            index: 1,
            content_block: anthropic::ContentBlock::ToolUse {
                id: "toolu_2".to_string(),
                name: "write_file".to_string(),
                input: json!({"path": "b.rs", "content": "test"}),
            },
        };
        accumulator.process_anthropic_event(&event2);

        let stop2 = anthropic::StreamEvent::ContentBlockStop { index: 1 };
        let events2 = accumulator.process_anthropic_event(&stop2);
        assert_eq!(events2.len(), 1);
        assert_eq!(events2[0].index, 1); // Index incremented
    }

    /// Test invalid JSON handling in arguments.
    #[test]
    fn test_invalid_json_arguments() {
        // OpenAI with malformed JSON
        #[allow(deprecated)]
        let response = openai::CreateChatCompletionResponse {
            id: "chatcmpl-invalid".to_string(),
            object: "chat.completion".to_string(),
            created: 1234567890,
            model: "gpt-4o".to_string(),
            choices: vec![openai::ChatChoice {
                index: 0,
                message: openai::ChatCompletionResponseMessage {
                    role: openai::Role::Assistant,
                    content: None,
                    refusal: None,
                    tool_calls: Some(vec![openai::ChatCompletionMessageToolCall {
                        id: "call_invalid".to_string(),
                        r#type: openai::ChatCompletionToolType::Function,
                        function: openai::FunctionCall {
                            name: "test_tool".to_string(),
                            arguments: "not valid json {".to_string(),
                        },
                    }]),
                    function_call: None,
                    audio: None,
                },
                finish_reason: Some(openai::FinishReason::ToolCalls),
                logprobs: None,
            }],
            usage: None,
            system_fingerprint: None,
            service_tier: None,
        };

        let events = extract_openai_complete(&response, 0);

        // Should still extract the event, with _raw field
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].tool_name, "test_tool");
        assert!(events[0].args.get("_raw").is_some());
    }
}
