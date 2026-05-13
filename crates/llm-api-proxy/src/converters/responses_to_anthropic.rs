// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Convert OpenAI Responses API to Anthropic API format
//!
//! This is the inverse of anthropic_to_responses.rs, translating from
//! Responses API back to Anthropic Messages API.

use anthropic_ai_sdk::types::message as anthropic;
use serde_json::Value;

use super::ConversionResponse;
use crate::openai_responses_types::*;

/// Convert Responses request to Anthropic request
///
/// Main transformations:
/// - `instructions` → `system` parameter
/// - Input items → Messages with content blocks
/// - FunctionCall items → ToolUse blocks
/// - FunctionCallOutput → ToolResult blocks
/// - Reasoning items → Thinking blocks (lossy for encrypted_content)
pub fn convert_request(
    request: ResponsesRequest,
) -> Result<ConversionResponse<anthropic::CreateMessageParams>, crate::Error> {
    let mut warnings = Vec::new();
    let mut messages = Vec::new();

    // Process input items and group them into messages
    let mut current_role: Option<ResponsesRole> = None;
    let mut current_blocks: Vec<anthropic::ContentBlock> = Vec::new();

    for item in request.input {
        match item {
            ResponsesInputItem::Message { role, content, .. } => {
                // Check if we need to flush the current message
                // Skip system/developer messages
                if matches!(role, ResponsesRole::System | ResponsesRole::Developer) {
                    warnings
                        .push("System/Developer message in input converted as text".to_string());
                    continue;
                }

                // Flush if role changes
                if let Some(prev_role) = current_role {
                    if (prev_role == ResponsesRole::User && role != ResponsesRole::User)
                        || (prev_role == ResponsesRole::Assistant
                            && role != ResponsesRole::Assistant)
                    {
                        flush_message(&mut messages, prev_role, &mut current_blocks);
                    }
                }

                current_role = Some(role);

                // Add content blocks
                for content_item in content {
                    match content_item {
                        ResponsesContent::InputText { text } => {
                            current_blocks.push(anthropic::ContentBlock::text(text));
                        }
                        ResponsesContent::OutputText { text } => {
                            current_blocks.push(anthropic::ContentBlock::text(text));
                        }
                        ResponsesContent::InputImage { image_url, file_id } => {
                            if let Some(url) = image_url {
                                // Parse image URL (data: or http:)
                                if let Some(source) = parse_image_url(&url) {
                                    current_blocks.push(anthropic::ContentBlock::Image { source });
                                } else {
                                    warnings.push(format!("Could not parse image URL: {}", url));
                                }
                            } else if let Some(_fid) = file_id {
                                warnings.push(
                                    "File IDs are not supported in Anthropic API".to_string(),
                                );
                            }
                        }
                        ResponsesContent::InputFile { .. } => {
                            warnings.push(
                                "File inputs are not directly supported in Anthropic API"
                                    .to_string(),
                            );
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
                // Parse arguments
                let input =
                    serde_json::from_str::<Value>(&arguments).unwrap_or(Value::String(arguments));

                // Add as ToolUse block to current message
                current_blocks.push(anthropic::ContentBlock::ToolUse {
                    id: call_id,
                    name,
                    input,
                });
            }
            ResponsesInputItem::FunctionCallOutput { call_id, output } => {
                // Flush any pending assistant message before adding tool result
                if let Some(role) = current_role {
                    if role == ResponsesRole::Assistant {
                        flush_message(&mut messages, role, &mut current_blocks);
                    }
                }

                // Tool results go in user messages
                current_role = Some(ResponsesRole::User);
                current_blocks.push(anthropic::ContentBlock::ToolResult {
                    tool_use_id: call_id,
                    content: output,
                });
            }
            ResponsesInputItem::ItemReference { id } => {
                warnings.push(format!(
                    "Item reference '{}' is not supported in Anthropic API",
                    id
                ));
            }
            ResponsesInputItem::Reasoning {
                summary,
                encrypted_content,
                ..
            } => {
                // Convert to thinking block
                if let Some(_encrypted) = encrypted_content {
                    warnings.push(
                        "Encrypted reasoning content cannot be preserved in Anthropic API"
                            .to_string(),
                    );
                }

                let thinking_text =
                    summary.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");

                if !thinking_text.is_empty() {
                    current_blocks.push(anthropic::ContentBlock::Thinking {
                        thinking: thinking_text,
                        signature: String::new(),
                    });
                }
            }
        }
    }

    // Flush any remaining message
    if let Some(role) = current_role {
        flush_message(&mut messages, role, &mut current_blocks);
    }

    if messages.is_empty() {
        return Err(crate::Error::Conversion {
            message: "No convertible messages in Responses request".to_string(),
        });
    }

    // Validate message alternation
    validate_message_alternation(&messages, &mut warnings);

    // Convert tools
    let tools = if let Some(tools) = request.tools {
        let mut anthropic_tools = Vec::new();
        for tool in tools {
            match tool {
                ResponsesTool::Function {
                    name,
                    description,
                    parameters,
                    ..
                } => anthropic_tools.push(anthropic::Tool {
                    name,
                    description,
                    input_schema: parameters,
                }),
                ResponsesTool::Unsupported => {
                    warnings.push(
                        "Unsupported Responses tool omitted from Anthropic request".to_string(),
                    );
                }
            }
        }
        if anthropic_tools.is_empty() {
            None
        } else {
            Some(anthropic_tools)
        }
    } else {
        None
    };

    let required = anthropic::RequiredMessageParams {
        model: request.model,
        messages,
        max_tokens: request.max_output_tokens.unwrap_or(1024),
    };

    let mut params = anthropic::CreateMessageParams::new(required);
    params.system = request.instructions;
    params.temperature = request.temperature;
    params.top_p = request.top_p;
    params.stream = request.stream;
    params.tools = tools;

    Ok(ConversionResponse {
        payload: params,
        warnings,
    })
}

/// Convert Anthropic response to Responses response
///
/// Main transformations:
/// - Content blocks → Output items
/// - ToolUse blocks → FunctionCall items
/// - Thinking blocks → Reasoning items
pub fn convert_response(
    response: anthropic::CreateMessageResponse,
) -> Result<ConversionResponse<ResponsesResponse>, crate::Error> {
    let mut warnings = Vec::new();
    let mut output = Vec::new();

    // Convert content blocks to output items
    let mut text_parts = Vec::new();

    for block in response.content {
        match block {
            anthropic::ContentBlock::Text { text } => {
                text_parts.push(text);
            }
            anthropic::ContentBlock::ToolUse { id, name, input } => {
                // Flush any pending text before adding tool call
                if !text_parts.is_empty() {
                    output.push(ResponsesOutputItem::Message {
                        role: ResponsesRole::Assistant,
                        content: vec![ResponsesContent::OutputText {
                            text: text_parts.join("\n\n"),
                        }],
                        id: None,
                    });
                    text_parts.clear();
                }

                // Add tool call
                let arguments = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                output.push(ResponsesOutputItem::FunctionCall {
                    call_id: id,
                    name,
                    arguments,
                    id: None,
                });
            }
            anthropic::ContentBlock::Thinking {
                thinking,
                signature: _,
            } => {
                // Flush any pending text
                if !text_parts.is_empty() {
                    output.push(ResponsesOutputItem::Message {
                        role: ResponsesRole::Assistant,
                        content: vec![ResponsesContent::OutputText {
                            text: text_parts.join("\n\n"),
                        }],
                        id: None,
                    });
                    text_parts.clear();
                }

                // Add reasoning item
                output.push(ResponsesOutputItem::Reasoning {
                    id: format!("reasoning_{}", uuid::Uuid::new_v4()),
                    encrypted_content: None,
                    summary: vec![ReasoningSummary {
                        type_: "summary_text".to_string(),
                        text: thinking,
                    }],
                });
            }
            anthropic::ContentBlock::RedactedThinking { .. } => {
                warnings.push(
                    "Redacted thinking cannot be fully represented in Responses API".to_string(),
                );
            }
            anthropic::ContentBlock::Image { .. } => {
                warnings.push(
                    "Image blocks in assistant responses are not supported in Responses API"
                        .to_string(),
                );
            }
            anthropic::ContentBlock::ToolResult { .. } => {
                warnings
                    .push("ToolResult blocks should not appear in assistant responses".to_string());
            }
        }
    }

    // Flush any remaining text
    if !text_parts.is_empty() {
        output.push(ResponsesOutputItem::Message {
            role: ResponsesRole::Assistant,
            content: vec![ResponsesContent::OutputText {
                text: text_parts.join("\n\n"),
            }],
            id: None,
        });
    }

    let status = response
        .stop_reason
        .map(map_stop_reason_to_status)
        .unwrap_or(ResponsesStatus::Completed);

    let usage = ResponsesUsage {
        input_tokens: response.usage.input_tokens,
        output_tokens: response.usage.output_tokens,
    };

    let payload = ResponsesResponse {
        id: response.id,
        status,
        output,
        usage: Some(usage),
        model: Some(response.model),
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Anthropic stream event to Responses stream chunk
pub fn convert_stream_chunk(
    event: anthropic::StreamEvent,
) -> Result<Option<ConversionResponse<ResponsesStreamChunk>>, crate::Error> {
    let warnings = Vec::new();

    let chunk = match event {
        anthropic::StreamEvent::ContentBlockDelta { index, delta } => {
            let delta = match delta {
                anthropic::ContentBlockDelta::TextDelta { text } => {
                    Some(ResponsesStreamDelta::OutputText { text })
                }
                anthropic::ContentBlockDelta::InputJsonDelta { partial_json } => {
                    Some(ResponsesStreamDelta::FunctionCall {
                        call_id: None,
                        name: None,
                        arguments: Some(partial_json),
                    })
                }
                anthropic::ContentBlockDelta::ThinkingDelta { .. }
                | anthropic::ContentBlockDelta::SignatureDelta { .. } => {
                    // Skip these for now
                    return Ok(None);
                }
            };

            ResponsesStreamChunk {
                type_: "response.output_item.delta".to_string(),
                delta,
                index: Some(index),
                response_id: None,
                status: None,
                usage: None,
            }
        }
        anthropic::StreamEvent::MessageDelta { delta, usage } => ResponsesStreamChunk {
            type_: "response.done".to_string(),
            delta: None,
            index: None,
            response_id: None,
            status: delta.stop_reason.map(map_stop_reason_to_status),
            usage: usage.map(|u| ResponsesUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
            }),
        },
        anthropic::StreamEvent::MessageStop => ResponsesStreamChunk {
            type_: "response.done".to_string(),
            delta: None,
            index: None,
            response_id: None,
            status: Some(ResponsesStatus::Completed),
            usage: None,
        },
        anthropic::StreamEvent::MessageStart { .. }
        | anthropic::StreamEvent::ContentBlockStart { .. }
        | anthropic::StreamEvent::ContentBlockStop { .. }
        | anthropic::StreamEvent::Ping => {
            return Ok(None);
        }
        anthropic::StreamEvent::Error { error } => {
            return Err(crate::Error::Conversion {
                message: format!("Anthropic stream error: {}", error.message),
            });
        }
    };

    Ok(Some(ConversionResponse {
        payload: chunk,
        warnings,
    }))
}

// Helper functions

fn flush_message(
    messages: &mut Vec<anthropic::Message>,
    role: ResponsesRole,
    blocks: &mut Vec<anthropic::ContentBlock>,
) {
    if blocks.is_empty() {
        return;
    }

    let anthropic_role = match role {
        ResponsesRole::User | ResponsesRole::System | ResponsesRole::Developer => {
            anthropic::Role::User
        }
        ResponsesRole::Assistant => anthropic::Role::Assistant,
    };

    messages.push(anthropic::Message::new_blocks(
        anthropic_role,
        std::mem::take(blocks),
    ));
}

fn validate_message_alternation(messages: &[anthropic::Message], warnings: &mut Vec<String>) {
    if messages.is_empty() {
        return;
    }

    for i in 1..messages.len() {
        let prev_role = &messages[i - 1].role;
        let curr_role = &messages[i].role;

        // Check if roles are the same by matching on both
        let same_role = matches!(
            (prev_role, curr_role),
            (anthropic::Role::User, anthropic::Role::User)
                | (anthropic::Role::Assistant, anthropic::Role::Assistant)
        );

        if same_role {
            warnings.push(format!(
                "Consecutive messages with same role at positions {} and {}",
                i - 1,
                i
            ));
        }
    }
}

fn parse_image_url(url: &str) -> Option<anthropic::ImageSource> {
    if let Some(data_part) = url.strip_prefix("data:") {
        // Format: data:<media_type>;base64,<data>
        let mut split = data_part.splitn(2, ',');
        let meta = split.next()?;
        let data = split.next()?.to_string();
        let mut meta_parts = meta.splitn(2, ';');
        let media_type = meta_parts.next()?.to_string();

        Some(anthropic::ImageSource {
            type_: "base64".to_string(),
            media_type,
            data,
        })
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Some(anthropic::ImageSource {
            type_: "url".to_string(),
            media_type: "image/jpeg".to_string(),
            data: url.to_string(),
        })
    } else {
        None
    }
}

fn map_stop_reason_to_status(reason: anthropic::StopReason) -> ResponsesStatus {
    match reason {
        anthropic::StopReason::EndTurn
        | anthropic::StopReason::ToolUse
        | anthropic::StopReason::StopSequence => ResponsesStatus::Completed,
        anthropic::StopReason::MaxTokens => ResponsesStatus::Incomplete,
        anthropic::StopReason::Refusal => ResponsesStatus::Failed,
    }
}
