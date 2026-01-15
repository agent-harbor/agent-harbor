// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Convert Anthropic API to OpenAI Responses API format
//!
//! This is a cross-family translation with different conventions:
//! - Anthropic uses content blocks (Text, ToolUse, ToolResult, Thinking)
//! - Responses uses typed items (Message, FunctionCall, FunctionCallOutput)
//! - Thinking blocks map to Reasoning items (with encrypted_content)

use anthropic_ai_sdk::types::message as anthropic;
use uuid::Uuid;

use super::ConversionResponse;
use crate::openai_responses_types::*;

/// Convert Anthropic request to Responses request
///
/// Main transformations:
/// - `system` string → `instructions` field
/// - Message blocks → Input items with role
/// - ToolUse blocks → FunctionCall items
/// - ToolResult blocks → FunctionCallOutput items
/// - Thinking blocks → Reasoning items
pub fn convert_request(
    request: anthropic::CreateMessageParams,
) -> Result<ConversionResponse<ResponsesRequest>, crate::Error> {
    let mut warnings = Vec::new();
    let mut input = Vec::new();

    // Process messages
    for message in request.messages {
        let items = convert_message_to_input(message, &mut warnings);
        input.extend(items);
    }

    if input.is_empty() {
        return Err(crate::Error::Conversion {
            message: "No convertible messages in Anthropic request".to_string(),
        });
    }

    // Convert tools
    let tools = request.tools.map(|tools| {
        tools
            .into_iter()
            .map(|tool| ResponsesTool::Function {
                name: tool.name,
                description: tool.description,
                parameters: tool.input_schema,
                strict: None,
            })
            .collect()
    });

    let payload = ResponsesRequest {
        model: request.model,
        instructions: request.system,
        input,
        tools,
        max_output_tokens: Some(request.max_tokens),
        temperature: request.temperature,
        top_p: request.top_p,
        stream: request.stream,
        include: None,
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Responses response to Anthropic response
///
/// Main transformations:
/// - Output items → Content blocks
/// - FunctionCall items → ToolUse blocks
/// - Status → StopReason
pub fn convert_response(
    response: ResponsesResponse,
) -> Result<ConversionResponse<anthropic::CreateMessageResponse>, crate::Error> {
    let mut warnings = Vec::new();

    let content = convert_output_to_blocks(&response.output, &mut warnings);

    if content.is_empty() {
        warnings.push("Empty content in response conversion".to_string());
    }

    let stop_reason = map_status_to_stop_reason(response.status, &content);

    let usage = response
        .usage
        .map(|u| anthropic::Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
        })
        .unwrap_or(anthropic::Usage {
            input_tokens: 0,
            output_tokens: 0,
        });

    let payload = anthropic::CreateMessageResponse {
        id: response.id,
        type_: "message".to_string(),
        role: anthropic::Role::Assistant,
        content,
        model: response.model.unwrap_or_else(|| "unknown".to_string()),
        stop_reason,
        stop_sequence: None,
        usage,
    };

    Ok(ConversionResponse { payload, warnings })
}

/// Convert Responses stream chunk to Anthropic stream event
pub fn convert_stream_chunk(
    chunk: ResponsesStreamChunk,
) -> Result<Option<ConversionResponse<anthropic::StreamEvent>>, crate::Error> {
    let warnings = Vec::new();

    let event = match chunk.type_.as_str() {
        "response.output_item.delta" => {
            if let Some(delta) = chunk.delta {
                match delta {
                    ResponsesStreamDelta::OutputText { text } => {
                        Some(anthropic::StreamEvent::ContentBlockDelta {
                            index: chunk.index.unwrap_or(0),
                            delta: anthropic::ContentBlockDelta::TextDelta { text },
                        })
                    }
                    ResponsesStreamDelta::FunctionCall { arguments, .. } => {
                        if let Some(args) = arguments {
                            Some(anthropic::StreamEvent::ContentBlockDelta {
                                index: chunk.index.unwrap_or(0),
                                delta: anthropic::ContentBlockDelta::InputJsonDelta {
                                    partial_json: args,
                                },
                            })
                        } else {
                            None
                        }
                    }
                }
            } else {
                None
            }
        }
        "response.done" => {
            if let Some(status) = chunk.status {
                let stop_reason = map_status_to_stop_reason(status, &[]);
                Some(anthropic::StreamEvent::MessageDelta {
                    delta: anthropic::MessageDeltaContent {
                        stop_reason,
                        stop_sequence: None,
                    },
                    usage: chunk.usage.map(|u| anthropic::StreamUsage {
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                    }),
                })
            } else {
                Some(anthropic::StreamEvent::MessageStop)
            }
        }
        _ => None,
    };

    if let Some(event) = event {
        Ok(Some(ConversionResponse {
            payload: event,
            warnings,
        }))
    } else {
        Ok(None)
    }
}

// Helper functions

fn convert_message_to_input(
    message: anthropic::Message,
    warnings: &mut Vec<String>,
) -> Vec<ResponsesInputItem> {
    let mut items = Vec::new();

    let role = match message.role {
        anthropic::Role::User => ResponsesRole::User,
        anthropic::Role::Assistant => ResponsesRole::Assistant,
    };

    // Group content blocks by type
    let mut text_parts = Vec::new();
    let mut other_items = Vec::new();

    // Extract blocks from MessageContent
    let blocks = match message.content {
        anthropic::MessageContent::Blocks { content } => content,
        anthropic::MessageContent::Text { content: text } => {
            return vec![ResponsesInputItem::Message {
                role,
                content: if role == ResponsesRole::User {
                    vec![ResponsesContent::InputText { text }]
                } else {
                    vec![ResponsesContent::OutputText { text }]
                },
                id: None,
            }];
        }
    };

    for block in blocks {
        match block {
            anthropic::ContentBlock::Text { text } => {
                text_parts.push(text);
            }
            anthropic::ContentBlock::Image { source } => {
                // Convert image to input format
                if role == ResponsesRole::User {
                    if source.type_ == "base64" {
                        other_items.push(ResponsesInputItem::Message {
                            role,
                            content: vec![ResponsesContent::InputImage {
                                image_url: Some(format!(
                                    "data:{};base64,{}",
                                    source.media_type, source.data
                                )),
                                file_id: None,
                            }],
                            id: None,
                        });
                    } else if source.type_ == "url" {
                        other_items.push(ResponsesInputItem::Message {
                            role,
                            content: vec![ResponsesContent::InputImage {
                                image_url: Some(source.data),
                                file_id: None,
                            }],
                            id: None,
                        });
                    }
                } else {
                    warnings.push(
                        "Images in assistant messages are not supported in Responses API"
                            .to_string(),
                    );
                }
            }
            anthropic::ContentBlock::ToolUse { id, name, input } => {
                let arguments = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                other_items.push(ResponsesInputItem::FunctionCall {
                    call_id: id,
                    name,
                    arguments,
                    id: None,
                });
            }
            anthropic::ContentBlock::ToolResult {
                tool_use_id,
                content,
            } => {
                other_items.push(ResponsesInputItem::FunctionCallOutput {
                    call_id: tool_use_id,
                    output: content,
                });
            }
            anthropic::ContentBlock::Thinking {
                thinking,
                signature: _,
            } => {
                // Convert thinking to reasoning item
                other_items.push(ResponsesInputItem::Reasoning {
                    id: format!("thinking_{}", Uuid::new_v4()),
                    encrypted_content: None,
                    summary: vec![ReasoningSummary {
                        type_: "summary_text".to_string(),
                        text: thinking,
                    }],
                });
            }
            anthropic::ContentBlock::RedactedThinking { .. } => {
                warnings.push(
                    "Redacted thinking blocks cannot be fully represented in Responses API"
                        .to_string(),
                );
            }
        }
    }

    // Add text message if we have text content
    if !text_parts.is_empty() {
        let content = if role == ResponsesRole::User {
            vec![ResponsesContent::InputText {
                text: text_parts.join("\n\n"),
            }]
        } else {
            vec![ResponsesContent::OutputText {
                text: text_parts.join("\n\n"),
            }]
        };

        items.push(ResponsesInputItem::Message {
            role,
            content,
            id: None,
        });
    }

    // Add other items
    items.extend(other_items);

    items
}

fn convert_output_to_blocks(
    output: &[ResponsesOutputItem],
    warnings: &mut Vec<String>,
) -> Vec<anthropic::ContentBlock> {
    let mut blocks = Vec::new();

    for item in output {
        match item {
            ResponsesOutputItem::Message { content, .. } => {
                for content_item in content {
                    match content_item {
                        ResponsesContent::OutputText { text } => {
                            blocks.push(anthropic::ContentBlock::text(text.clone()));
                        }
                        ResponsesContent::InputText { text } => {
                            warnings.push("Input text in output message is unusual".to_string());
                            blocks.push(anthropic::ContentBlock::text(text.clone()));
                        }
                        ResponsesContent::InputImage { .. }
                        | ResponsesContent::InputFile { .. } => {
                            warnings.push("Input content in output is not supported".to_string());
                        }
                    }
                }
            }
            ResponsesOutputItem::FunctionCall {
                call_id,
                name,
                arguments,
                ..
            } => {
                let input = serde_json::from_str(arguments)
                    .unwrap_or_else(|_| serde_json::Value::String(arguments.clone()));
                blocks.push(anthropic::ContentBlock::ToolUse {
                    id: call_id.clone(),
                    name: name.clone(),
                    input,
                });
            }
            ResponsesOutputItem::Reasoning {
                summary,
                encrypted_content,
                ..
            } => {
                // Convert reasoning to thinking block
                // Note: This is lossy - encrypted_content cannot be fully preserved
                if let Some(encrypted) = encrypted_content {
                    warnings.push(format!(
                        "Encrypted reasoning content cannot be preserved (length: {})",
                        encrypted.len()
                    ));
                }

                let thinking_text =
                    summary.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");

                if !thinking_text.is_empty() {
                    blocks.push(anthropic::ContentBlock::Thinking {
                        thinking: thinking_text,
                        signature: String::new(),
                    });
                }
            }
        }
    }

    blocks
}

fn map_status_to_stop_reason(
    status: ResponsesStatus,
    content: &[anthropic::ContentBlock],
) -> Option<anthropic::StopReason> {
    match status {
        ResponsesStatus::Completed => {
            // Check if there are tool uses in the content
            let has_tool_use = content
                .iter()
                .any(|block| matches!(block, anthropic::ContentBlock::ToolUse { .. }));

            if has_tool_use {
                Some(anthropic::StopReason::ToolUse)
            } else {
                Some(anthropic::StopReason::EndTurn)
            }
        }
        ResponsesStatus::Incomplete => Some(anthropic::StopReason::MaxTokens),
        ResponsesStatus::Failed => Some(anthropic::StopReason::Refusal),
        ResponsesStatus::Cancelled => Some(anthropic::StopReason::StopSequence),
    }
}
