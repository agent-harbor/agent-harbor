// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Convert OpenAI Chat API to OpenAI Responses API format
//!
//! This converter translates between two OpenAI API formats:
//! - Chat Completions API (/v1/chat/completions) - Standard chat format
//! - Responses API (/v1/responses) - Used by GPT-5/Codex
//!
//! Since both are OpenAI family APIs, the conversion is relatively straightforward,
//! mainly involving structural reshaping rather than semantic translation.

use async_openai::types as openai;
use uuid::Uuid;

use super::ConversionResponse;
use crate::openai_responses_types::*;

/// Convert OpenAI Chat request to Responses request
///
/// Main transformations:
/// - `messages` array → `input` array with typed items
/// - System messages → `instructions` field
/// - Message content → typed content items (input_text, output_text)
/// - Tool calls → function_call items
pub fn convert_request(
    request: openai::CreateChatCompletionRequest,
) -> Result<ConversionResponse<ResponsesRequest>, crate::Error> {
    let mut warnings = Vec::new();
    let mut input = Vec::new();
    let mut instructions_parts = Vec::new();

    // Process messages
    for message in request.messages {
        match message {
            openai::ChatCompletionRequestMessage::System(system) => {
                // Extract system content and add to instructions
                let text = extract_system_content(system.content);
                if !text.is_empty() {
                    instructions_parts.push(text);
                }
            }
            openai::ChatCompletionRequestMessage::Developer(dev) => {
                // Extract developer content and add to instructions
                let text = extract_developer_content(dev.content);
                if !text.is_empty() {
                    instructions_parts.push(text);
                }
            }
            openai::ChatCompletionRequestMessage::User(user) => {
                let item = convert_user_message(user, &mut warnings);
                input.push(item);
            }
            openai::ChatCompletionRequestMessage::Assistant(assistant) => {
                let items = convert_assistant_message(assistant, &mut warnings);
                input.extend(items);
            }
            openai::ChatCompletionRequestMessage::Tool(tool) => {
                let item = convert_tool_message(tool);
                input.push(item);
            }
            openai::ChatCompletionRequestMessage::Function(function) => {
                let item = convert_function_message(function);
                input.push(item);
            }
        }
    }

    if input.is_empty() {
        return Err(crate::Error::Conversion {
            message: "No convertible messages present in Chat request".to_string(),
        });
    }

    // Convert tools
    let tools = request.tools.map(|tools| {
        tools
            .into_iter()
            .map(|tool| ResponsesTool::Function {
                name: tool.function.name,
                description: tool.function.description,
                parameters: tool
                    .function
                    .parameters
                    .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}})),
                strict: tool.function.strict,
            })
            .collect()
    });

    #[allow(deprecated)]
    let payload = ResponsesRequest {
        model: request.model,
        instructions: if instructions_parts.is_empty() {
            None
        } else {
            Some(instructions_parts.join("\n\n"))
        },
        input,
        tools,
        max_output_tokens: request.max_completion_tokens.or(request.max_tokens),
        temperature: request.temperature,
        top_p: request.top_p,
        stream: request.stream,
        include: None,
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Responses response to Chat response
///
/// Main transformations:
/// - `output` items → `choices` with messages
/// - Function calls in output → tool_calls in message
/// - `status` → `finish_reason`
pub fn convert_response(
    response: ResponsesResponse,
) -> Result<ConversionResponse<openai::CreateChatCompletionResponse>, crate::Error> {
    let mut warnings = Vec::new();

    // Collect content from output items
    let (content, tool_calls) = extract_output_content(&response.output, &mut warnings);

    let finish_reason = map_status_to_finish_reason(response.status, !tool_calls.is_empty());

    #[allow(deprecated)]
    let message = openai::ChatCompletionResponseMessage {
        content,
        refusal: None,
        role: openai::Role::Assistant,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        function_call: None,
        audio: None,
    };

    let choice = openai::ChatChoice {
        index: 0,
        message,
        finish_reason: Some(finish_reason),
        logprobs: None,
    };

    let usage = response.usage.map(|u| openai::CompletionUsage {
        prompt_tokens: u.input_tokens,
        completion_tokens: u.output_tokens,
        total_tokens: u.input_tokens + u.output_tokens,
        ..Default::default()
    });

    let payload = openai::CreateChatCompletionResponse {
        id: format!("chatcmpl-{}", response.id),
        choices: vec![choice],
        created: chrono::Utc::now().timestamp() as u32,
        model: response.model.unwrap_or_else(|| "unknown".to_string()),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion".to_string(),
        usage,
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Responses stream chunk to Chat stream chunk
pub fn convert_stream_chunk(
    chunk: ResponsesStreamChunk,
) -> Result<Option<ConversionResponse<openai::CreateChatCompletionStreamResponse>>, crate::Error> {
    let warnings = Vec::new();

    // Handle different event types
    let delta = match chunk.type_.as_str() {
        "response.output_item.delta" => {
            if let Some(delta) = chunk.delta {
                match delta {
                    ResponsesStreamDelta::OutputText { text } =>
                    {
                        #[allow(deprecated)]
                        openai::ChatCompletionStreamResponseDelta {
                            content: Some(text),
                            function_call: None,
                            tool_calls: None,
                            role: Some(openai::Role::Assistant),
                            refusal: None,
                        }
                    }
                    ResponsesStreamDelta::FunctionCall {
                        call_id,
                        name,
                        arguments,
                    } =>
                    {
                        #[allow(deprecated)]
                        openai::ChatCompletionStreamResponseDelta {
                            content: None,
                            function_call: None,
                            tool_calls: Some(vec![openai::ChatCompletionMessageToolCallChunk {
                                index: 0,
                                id: call_id,
                                r#type: Some(openai::ChatCompletionToolType::Function),
                                function: Some(openai::FunctionCallStream { name, arguments }),
                            }]),
                            role: Some(openai::Role::Assistant),
                            refusal: None,
                        }
                    }
                }
            } else {
                return Ok(None);
            }
        }
        "response.done" =>
        {
            #[allow(deprecated)]
            openai::ChatCompletionStreamResponseDelta {
                content: None,
                function_call: None,
                tool_calls: None,
                role: Some(openai::Role::Assistant),
                refusal: None,
            }
        }
        _ => {
            // Skip other event types
            return Ok(None);
        }
    };

    let finish_reason = if chunk.type_ == "response.done" {
        chunk.status.map(|s| map_status_to_finish_reason(s, false))
    } else {
        None
    };

    let payload = openai::CreateChatCompletionStreamResponse {
        id: chunk.response_id.unwrap_or_else(|| format!("chatcmpl-{}", Uuid::new_v4())),
        choices: vec![openai::ChatChoiceStream {
            index: 0,
            delta,
            finish_reason,
            logprobs: None,
        }],
        created: chrono::Utc::now().timestamp() as u32,
        model: "responses-proxy".to_string(),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion.chunk".to_string(),
        usage: chunk.usage.map(|u| openai::CompletionUsage {
            prompt_tokens: u.input_tokens,
            completion_tokens: u.output_tokens,
            total_tokens: u.input_tokens + u.output_tokens,
            ..Default::default()
        }),
    };

    Ok(Some(ConversionResponse { payload, warnings }))
}

// Helper functions

fn extract_system_content(content: openai::ChatCompletionRequestSystemMessageContent) -> String {
    match content {
        openai::ChatCompletionRequestSystemMessageContent::Text(text) => text,
        openai::ChatCompletionRequestSystemMessageContent::Array(parts) => parts
            .into_iter()
            .map(|part| match part {
                openai::ChatCompletionRequestSystemMessageContentPart::Text(t) => t.text,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn extract_developer_content(
    content: openai::ChatCompletionRequestDeveloperMessageContent,
) -> String {
    match content {
        openai::ChatCompletionRequestDeveloperMessageContent::Text(text) => text,
        openai::ChatCompletionRequestDeveloperMessageContent::Array(parts) => {
            parts.into_iter().map(|part| part.text).collect::<Vec<_>>().join("\n")
        }
    }
}

fn convert_user_message(
    message: openai::ChatCompletionRequestUserMessage,
    warnings: &mut Vec<String>,
) -> ResponsesInputItem {
    let content = match message.content {
        openai::ChatCompletionRequestUserMessageContent::Text(text) => {
            vec![ResponsesContent::InputText { text }]
        }
        openai::ChatCompletionRequestUserMessageContent::Array(parts) => {
            let mut content_items = Vec::new();
            for part in parts {
                match part {
                    openai::ChatCompletionRequestUserMessageContentPart::Text(t) => {
                        content_items.push(ResponsesContent::InputText { text: t.text });
                    }
                    openai::ChatCompletionRequestUserMessageContentPart::ImageUrl(img) => {
                        content_items.push(ResponsesContent::InputImage {
                            image_url: Some(img.image_url.url),
                            file_id: None,
                        });
                    }
                    openai::ChatCompletionRequestUserMessageContentPart::InputAudio(_) => {
                        warnings.push("Audio input is not supported in Responses API".to_string());
                    }
                }
            }
            if content_items.is_empty() {
                content_items.push(ResponsesContent::InputText {
                    text: String::new(),
                });
            }
            content_items
        }
    };

    ResponsesInputItem::Message {
        role: ResponsesRole::User,
        content,
        id: None,
    }
}

fn convert_assistant_message(
    message: openai::ChatCompletionRequestAssistantMessage,
    warnings: &mut Vec<String>,
) -> Vec<ResponsesInputItem> {
    let mut items = Vec::new();

    // Add message content if present
    if let Some(content) = message.content {
        let content_items = match content {
            openai::ChatCompletionRequestAssistantMessageContent::Text(text) => {
                vec![ResponsesContent::OutputText { text }]
            }
            openai::ChatCompletionRequestAssistantMessageContent::Array(parts) => parts
                .into_iter()
                .map(|part| match part {
                    openai::ChatCompletionRequestAssistantMessageContentPart::Text(t) => {
                        ResponsesContent::OutputText { text: t.text }
                    }
                    openai::ChatCompletionRequestAssistantMessageContentPart::Refusal(r) => {
                        ResponsesContent::OutputText { text: r.refusal }
                    }
                })
                .collect(),
        };

        if !content_items.is_empty() {
            items.push(ResponsesInputItem::Message {
                role: ResponsesRole::Assistant,
                content: content_items,
                id: None,
            });
        }
    }

    // Add tool calls as separate items
    if let Some(tool_calls) = message.tool_calls {
        for call in tool_calls {
            items.push(ResponsesInputItem::FunctionCall {
                call_id: call.id,
                name: call.function.name,
                arguments: call.function.arguments,
                id: None,
            });
        }
    }

    #[allow(deprecated)]
    if let Some(function_call) = message.function_call {
        items.push(ResponsesInputItem::FunctionCall {
            call_id: format!("call_{}", Uuid::new_v4()),
            name: function_call.name,
            arguments: function_call.arguments,
            id: None,
        });
    }

    // If no items were added, add an empty message
    if items.is_empty() {
        warnings.push("Empty assistant message converted".to_string());
        items.push(ResponsesInputItem::Message {
            role: ResponsesRole::Assistant,
            content: vec![ResponsesContent::OutputText {
                text: String::new(),
            }],
            id: None,
        });
    }

    items
}

fn convert_tool_message(message: openai::ChatCompletionRequestToolMessage) -> ResponsesInputItem {
    let output = match message.content {
        openai::ChatCompletionRequestToolMessageContent::Text(text) => text,
        openai::ChatCompletionRequestToolMessageContent::Array(parts) => parts
            .into_iter()
            .map(|part| match part {
                openai::ChatCompletionRequestToolMessageContentPart::Text(t) => t.text,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };

    ResponsesInputItem::FunctionCallOutput {
        call_id: message.tool_call_id,
        output,
    }
}

fn convert_function_message(
    message: openai::ChatCompletionRequestFunctionMessage,
) -> ResponsesInputItem {
    ResponsesInputItem::FunctionCallOutput {
        call_id: format!("fn_{}", message.name),
        output: message.content.unwrap_or_default(),
    }
}

fn extract_output_content(
    output: &[ResponsesOutputItem],
    warnings: &mut Vec<String>,
) -> (Option<String>, Vec<openai::ChatCompletionMessageToolCall>) {
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();

    for item in output {
        match item {
            ResponsesOutputItem::Message { content, .. } => {
                for content_item in content {
                    if let ResponsesContent::OutputText { text } = content_item {
                        text_parts.push(text.clone());
                    }
                }
            }
            ResponsesOutputItem::FunctionCall {
                call_id,
                name,
                arguments,
                ..
            } => {
                tool_calls.push(openai::ChatCompletionMessageToolCall {
                    id: call_id.clone(),
                    r#type: openai::ChatCompletionToolType::Function,
                    function: openai::FunctionCall {
                        name: name.clone(),
                        arguments: arguments.clone(),
                    },
                });
            }
            ResponsesOutputItem::Reasoning { .. } => {
                warnings
                    .push("Reasoning blocks are not included in Chat API responses".to_string());
            }
        }
    }

    let content = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join("\n\n"))
    };

    (content, tool_calls)
}

fn map_status_to_finish_reason(
    status: ResponsesStatus,
    has_tool_calls: bool,
) -> openai::FinishReason {
    match status {
        ResponsesStatus::Completed => {
            if has_tool_calls {
                openai::FinishReason::ToolCalls
            } else {
                openai::FinishReason::Stop
            }
        }
        ResponsesStatus::Failed => openai::FinishReason::ContentFilter,
        ResponsesStatus::Cancelled => openai::FinishReason::Stop,
        ResponsesStatus::Incomplete => openai::FinishReason::Length,
    }
}
