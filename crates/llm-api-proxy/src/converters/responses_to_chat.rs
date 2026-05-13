// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Convert OpenAI Responses API to OpenAI Chat API format
//!
//! This converter translates from the Responses API back to the Chat Completions API.
//! This is the inverse of chat_to_responses.rs.

use async_openai::types as openai;

use super::ConversionResponse;
use crate::openai_responses_types::*;

/// Convert Responses request to Chat request
///
/// Main transformations:
/// - `instructions` field → system message
/// - `input` items → `messages` array
/// - Function call items → tool messages or assistant tool_calls
pub fn convert_request(
    request: ResponsesRequest,
) -> Result<ConversionResponse<openai::CreateChatCompletionRequest>, crate::Error> {
    let mut warnings = Vec::new();
    let mut messages = Vec::new();

    // Add system message from instructions if present
    if let Some(instructions) = request.instructions {
        if !instructions.is_empty() {
            messages.push(openai::ChatCompletionRequestMessage::System(
                openai::ChatCompletionRequestSystemMessage {
                    content: openai::ChatCompletionRequestSystemMessageContent::Text(instructions),
                    name: None,
                },
            ));
        }
    }

    // Convert input items to messages
    let mut pending_tool_calls: Vec<openai::ChatCompletionMessageToolCall> = Vec::new();
    let mut pending_assistant_content: Vec<String> = Vec::new();

    for item in request.input {
        match item {
            ResponsesInputItem::Message { role, content, .. } => {
                // Flush any pending assistant data before processing a new message
                if !pending_tool_calls.is_empty() || !pending_assistant_content.is_empty() {
                    flush_assistant_message(
                        &mut messages,
                        &mut pending_assistant_content,
                        &mut pending_tool_calls,
                    );
                }

                match role {
                    ResponsesRole::System | ResponsesRole::Developer => {
                        // Add as system message
                        let text = extract_message_text(&content);
                        if !text.is_empty() {
                            messages.push(openai::ChatCompletionRequestMessage::System(
                                openai::ChatCompletionRequestSystemMessage {
                                    content:
                                        openai::ChatCompletionRequestSystemMessageContent::Text(
                                            text,
                                        ),
                                    name: None,
                                },
                            ));
                        }
                    }
                    ResponsesRole::User => {
                        messages.push(convert_user_message_to_chat(content, &mut warnings));
                    }
                    ResponsesRole::Assistant => {
                        // For assistant messages, collect content
                        let text = extract_message_text(&content);
                        if !text.is_empty() {
                            pending_assistant_content.push(text);
                        }
                    }
                }
            }
            ResponsesInputItem::FunctionCall {
                call_id,
                name,
                arguments,
                ..
            } => {
                // Collect tool calls for the current assistant message
                pending_tool_calls.push(openai::ChatCompletionMessageToolCall {
                    id: call_id,
                    r#type: openai::ChatCompletionToolType::Function,
                    function: openai::FunctionCall { name, arguments },
                });
            }
            ResponsesInputItem::FunctionCallOutput { call_id, output } => {
                // Flush any pending assistant data
                if !pending_tool_calls.is_empty() || !pending_assistant_content.is_empty() {
                    flush_assistant_message(
                        &mut messages,
                        &mut pending_assistant_content,
                        &mut pending_tool_calls,
                    );
                }

                // Add as tool message
                messages.push(openai::ChatCompletionRequestMessage::Tool(
                    openai::ChatCompletionRequestToolMessage {
                        content: openai::ChatCompletionRequestToolMessageContent::Text(output),
                        tool_call_id: call_id,
                    },
                ));
            }
            ResponsesInputItem::ItemReference { id } => {
                warnings.push(format!(
                    "Item reference '{}' cannot be represented in Chat API",
                    id
                ));
            }
            ResponsesInputItem::Reasoning { .. } => {
                warnings
                    .push("Reasoning blocks in input are not supported in Chat API".to_string());
            }
        }
    }

    // Flush any remaining assistant data
    if !pending_tool_calls.is_empty() || !pending_assistant_content.is_empty() {
        flush_assistant_message(
            &mut messages,
            &mut pending_assistant_content,
            &mut pending_tool_calls,
        );
    }

    if messages.is_empty() {
        return Err(crate::Error::Conversion {
            message: "No convertible input items in Responses request".to_string(),
        });
    }

    // Convert tools
    let tools = if let Some(tools) = request.tools {
        let mut chat_tools = Vec::new();
        for tool in tools {
            match tool {
                ResponsesTool::Function {
                    name,
                    description,
                    parameters,
                    strict,
                } => chat_tools.push(openai::ChatCompletionTool {
                    r#type: openai::ChatCompletionToolType::Function,
                    function: openai::FunctionObject {
                        name,
                        description,
                        parameters: Some(parameters),
                        strict,
                    },
                }),
                ResponsesTool::Unsupported => {
                    warnings
                        .push("Unsupported Responses tool omitted from Chat request".to_string());
                }
            }
        }
        if chat_tools.is_empty() {
            None
        } else {
            Some(chat_tools)
        }
    } else {
        None
    };

    #[allow(deprecated)]
    let payload = openai::CreateChatCompletionRequest {
        model: request.model,
        messages,
        temperature: request.temperature,
        top_p: request.top_p,
        stream: request.stream,
        max_completion_tokens: request.max_output_tokens,
        tools,
        ..Default::default()
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Chat response to Responses response
///
/// Main transformations:
/// - Choices → output items
/// - Tool calls → function_call items
/// - finish_reason → status
pub fn convert_response(
    response: openai::CreateChatCompletionResponse,
) -> Result<ConversionResponse<ResponsesResponse>, crate::Error> {
    let warnings = Vec::new();

    if response.choices.is_empty() {
        return Err(crate::Error::Conversion {
            message: "Chat response contains no choices".to_string(),
        });
    }

    let first_choice = &response.choices[0];
    let mut output = Vec::new();

    // Convert message content
    if let Some(content) = &first_choice.message.content {
        if !content.is_empty() {
            output.push(ResponsesOutputItem::Message {
                role: ResponsesRole::Assistant,
                content: vec![ResponsesContent::OutputText {
                    text: content.clone(),
                }],
                id: None,
            });
        }
    }

    // Convert tool calls
    if let Some(tool_calls) = &first_choice.message.tool_calls {
        for call in tool_calls {
            output.push(ResponsesOutputItem::FunctionCall {
                call_id: call.id.clone(),
                name: call.function.name.clone(),
                arguments: call.function.arguments.clone(),
                id: None,
            });
        }
    }

    // Determine status from finish_reason
    let status = first_choice
        .finish_reason
        .map(map_finish_reason_to_status)
        .unwrap_or(ResponsesStatus::Completed);

    let usage = response.usage.map(|u| ResponsesUsage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
    });

    let payload = ResponsesResponse {
        id: response.id.trim_start_matches("chatcmpl-").to_string(),
        status,
        output,
        usage,
        model: Some(response.model),
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Chat stream chunk to Responses stream chunk
pub fn convert_stream_chunk(
    chunk: openai::CreateChatCompletionStreamResponse,
) -> Result<Option<ConversionResponse<ResponsesStreamChunk>>, crate::Error> {
    let warnings = Vec::new();

    if chunk.choices.is_empty() {
        return Ok(None);
    }

    let choice = &chunk.choices[0];

    // Determine event type and delta
    let (type_, delta) = if let Some(content) = &choice.delta.content {
        (
            "response.output_item.delta",
            Some(ResponsesStreamDelta::OutputText {
                text: content.clone(),
            }),
        )
    } else if let Some(tool_calls) = &choice.delta.tool_calls {
        if let Some(call) = tool_calls.first() {
            if let Some(function) = &call.function {
                (
                    "response.output_item.delta",
                    Some(ResponsesStreamDelta::FunctionCall {
                        call_id: call.id.clone(),
                        name: function.name.clone(),
                        arguments: function.arguments.clone(),
                    }),
                )
            } else {
                return Ok(None);
            }
        } else {
            return Ok(None);
        }
    } else if choice.finish_reason.is_some() {
        ("response.done", None)
    } else {
        return Ok(None);
    };

    let status = choice.finish_reason.map(map_finish_reason_to_status);

    let usage = chunk.usage.map(|u| ResponsesUsage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
    });

    let payload = ResponsesStreamChunk {
        type_: type_.to_string(),
        delta,
        index: Some(0),
        response_id: Some(chunk.id),
        status,
        usage,
    };

    Ok(Some(ConversionResponse { payload, warnings }))
}

// Helper functions

fn flush_assistant_message(
    messages: &mut Vec<openai::ChatCompletionRequestMessage>,
    content: &mut Vec<String>,
    tool_calls: &mut Vec<openai::ChatCompletionMessageToolCall>,
) {
    let combined_content = if content.is_empty() {
        None
    } else {
        Some(openai::ChatCompletionRequestAssistantMessageContent::Text(
            content.join("\n\n"),
        ))
    };

    #[allow(deprecated)]
    let assistant_msg = openai::ChatCompletionRequestAssistantMessage {
        content: combined_content,
        refusal: None,
        name: None,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(std::mem::take(tool_calls))
        },
        function_call: None,
        audio: None,
    };

    messages.push(openai::ChatCompletionRequestMessage::Assistant(
        assistant_msg,
    ));
    content.clear();
}

fn extract_message_text(content: &[ResponsesContent]) -> String {
    content
        .iter()
        .filter_map(|item| match item {
            ResponsesContent::InputText { text } | ResponsesContent::OutputText { text } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn convert_user_message_to_chat(
    content: Vec<ResponsesContent>,
    warnings: &mut Vec<String>,
) -> openai::ChatCompletionRequestMessage {
    // Check if we have only text content
    let all_text = content.iter().all(|item| matches!(item, ResponsesContent::InputText { .. }));

    if all_text {
        // Simple text message
        let text = extract_message_text(&content);
        openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
            content: openai::ChatCompletionRequestUserMessageContent::Text(text),
            name: None,
        })
    } else {
        // Array of content parts
        let parts: Vec<openai::ChatCompletionRequestUserMessageContentPart> = content
            .into_iter()
            .filter_map(|item| match item {
                ResponsesContent::InputText { text } => {
                    Some(openai::ChatCompletionRequestUserMessageContentPart::Text(
                        openai::ChatCompletionRequestMessageContentPartText { text },
                    ))
                }
                ResponsesContent::InputImage { image_url, file_id } => {
                    if let Some(url) = image_url {
                        Some(
                            openai::ChatCompletionRequestUserMessageContentPart::ImageUrl(
                                openai::ChatCompletionRequestMessageContentPartImage {
                                    image_url: openai::ImageUrl { url, detail: None },
                                },
                            ),
                        )
                    } else if let Some(_file_id) = file_id {
                        warnings.push(
                            "File IDs in images are not directly supported in Chat API".to_string(),
                        );
                        None
                    } else {
                        None
                    }
                }
                ResponsesContent::InputFile { .. } => {
                    warnings.push("File inputs are not supported in Chat API".to_string());
                    None
                }
                ResponsesContent::OutputText { .. } => {
                    warnings.push("Output text in user message is unusual".to_string());
                    None
                }
            })
            .collect();

        openai::ChatCompletionRequestMessage::User(openai::ChatCompletionRequestUserMessage {
            content: openai::ChatCompletionRequestUserMessageContent::Array(parts),
            name: None,
        })
    }
}

fn map_finish_reason_to_status(reason: openai::FinishReason) -> ResponsesStatus {
    match reason {
        openai::FinishReason::Stop
        | openai::FinishReason::ToolCalls
        | openai::FinishReason::FunctionCall => ResponsesStatus::Completed,
        openai::FinishReason::Length => ResponsesStatus::Incomplete,
        openai::FinishReason::ContentFilter => ResponsesStatus::Failed,
    }
}
