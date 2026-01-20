// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for translation common infrastructure
//!
//! These tests verify that extraction and emission functions work correctly
//! for all supported API formats, and that roundtrips preserve information.

use serde_json::json;

use super::*;

/// Tests tool definition extraction from OpenAI Chat format.
#[test]
fn unit_tool_def_extraction_openai() {
    let payload = json!({
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather for a location",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "location": { "type": "string" }
                        },
                        "required": ["location"]
                    }
                }
            }
        ]
    });

    let tools = extractors::extract_tools_openai(&payload);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "get_weather");
    assert_eq!(
        tools[0].description,
        Some("Get weather for a location".to_string())
    );
    assert_eq!(tools[0].parameters["type"], "object");
}

/// Tests tool definition extraction from Anthropic Messages format.
#[test]
fn unit_tool_def_extraction_anthropic() {
    let payload = json!({
        "tools": [
            {
                "name": "get_weather",
                "description": "Get weather for a location",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "location": { "type": "string" }
                    },
                    "required": ["location"]
                }
            }
        ]
    });

    let tools = extractors::extract_tools_anthropic(&payload);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "get_weather");
    assert_eq!(
        tools[0].description,
        Some("Get weather for a location".to_string())
    );
    assert_eq!(tools[0].parameters["type"], "object");
}

/// Tests tool definition extraction from OpenAI Responses format.
#[test]
fn unit_tool_def_extraction_responses() {
    let payload = json!({
        "tools": [
            {
                "type": "function",
                "name": "get_weather",
                "description": "Get weather for a location",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "location": { "type": "string" }
                    },
                    "required": ["location"]
                }
            }
        ]
    });

    let tools = extractors::extract_tools_responses(&payload);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "get_weather");
    assert_eq!(
        tools[0].description,
        Some("Get weather for a location".to_string())
    );
    assert_eq!(tools[0].parameters["type"], "object");
}

/// Verifies empty payload returns empty tool list for all formats.
#[test]
fn unit_tool_def_extraction_empty() {
    let payload = json!({});

    assert_eq!(extractors::extract_tools_openai(&payload).len(), 0);
    assert_eq!(extractors::extract_tools_anthropic(&payload).len(), 0);
    assert_eq!(extractors::extract_tools_responses(&payload).len(), 0);
}

/// Verifies tools without description field are extracted with None.
#[test]
fn unit_tool_def_extraction_no_description() {
    let payload_openai = json!({
        "tools": [{
            "type": "function",
            "function": {
                "name": "simple_tool",
                "parameters": { "type": "object" }
            }
        }]
    });

    let tools = extractors::extract_tools_openai(&payload_openai);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "simple_tool");
    assert_eq!(tools[0].description, None);
}

/// Tests tool definitions survive extract/emit roundtrip for all formats.
#[test]
fn unit_tool_def_roundtrip_all_formats() {
    // Create a sample tool definition
    let original = ToolDef {
        name: "calculate".to_string(),
        description: Some("Perform a calculation".to_string()),
        parameters: json!({
            "type": "object",
            "properties": {
                "expression": { "type": "string" }
            }
        }),
    };

    // Test OpenAI Chat roundtrip
    let openai_json = emitters::emit_tools_openai(std::slice::from_ref(&original));
    let extracted_openai = extractors::extract_tools_openai(&json!({ "tools": openai_json }));
    assert_eq!(extracted_openai.len(), 1);
    assert_eq!(extracted_openai[0].name, original.name);
    assert_eq!(extracted_openai[0].description, original.description);

    // Test Anthropic roundtrip
    let anthropic_json = emitters::emit_tools_anthropic(std::slice::from_ref(&original));
    let extracted_anthropic =
        extractors::extract_tools_anthropic(&json!({ "tools": anthropic_json }));
    assert_eq!(extracted_anthropic.len(), 1);
    assert_eq!(extracted_anthropic[0].name, original.name);
    assert_eq!(extracted_anthropic[0].description, original.description);

    // Test OpenAI Responses roundtrip
    let responses_json = emitters::emit_tools_responses(std::slice::from_ref(&original));
    let extracted_responses =
        extractors::extract_tools_responses(&json!({ "tools": responses_json }));
    assert_eq!(extracted_responses.len(), 1);
    assert_eq!(extracted_responses[0].name, original.name);
    assert_eq!(extracted_responses[0].description, original.description);
}

/// Tests comprehensive stop reason mapping between all API format pairs.
#[test]
fn unit_stop_reason_mapping_matrix() {
    use mappings::map_stop_reason;
    use types::ApiFormat::*;

    // Test all mappings from OpenAI Chat
    assert_eq!(map_stop_reason(OpenAIChat, Anthropic, "stop"), "end_turn");
    assert_eq!(
        map_stop_reason(OpenAIChat, Anthropic, "length"),
        "max_tokens"
    );
    assert_eq!(
        map_stop_reason(OpenAIChat, Anthropic, "tool_calls"),
        "tool_use"
    );

    assert_eq!(
        map_stop_reason(OpenAIChat, OpenAIResponses, "stop"),
        "completed"
    );
    assert_eq!(
        map_stop_reason(OpenAIChat, OpenAIResponses, "length"),
        "incomplete"
    );

    // Test all mappings from Anthropic
    assert_eq!(map_stop_reason(Anthropic, OpenAIChat, "end_turn"), "stop");
    assert_eq!(
        map_stop_reason(Anthropic, OpenAIChat, "max_tokens"),
        "length"
    );
    assert_eq!(
        map_stop_reason(Anthropic, OpenAIChat, "tool_use"),
        "tool_calls"
    );

    assert_eq!(
        map_stop_reason(Anthropic, OpenAIResponses, "end_turn"),
        "completed"
    );
    assert_eq!(
        map_stop_reason(Anthropic, OpenAIResponses, "max_tokens"),
        "incomplete"
    );

    // Test all mappings from OpenAI Responses
    assert_eq!(
        map_stop_reason(OpenAIResponses, OpenAIChat, "completed"),
        "stop"
    );
    assert_eq!(
        map_stop_reason(OpenAIResponses, OpenAIChat, "incomplete"),
        "length"
    );

    assert_eq!(
        map_stop_reason(OpenAIResponses, Anthropic, "completed"),
        "end_turn"
    );
    assert_eq!(
        map_stop_reason(OpenAIResponses, Anthropic, "incomplete"),
        "max_tokens"
    );
}

/// Tests tool call extraction from response payloads in all API formats.
#[test]
fn unit_tool_call_extraction_all_formats() {
    // Test OpenAI Chat format
    let openai_response = json!({
        "choices": [{
            "message": {
                "tool_calls": [{
                    "id": "call_123",
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"location\": \"NYC\"}"
                    }
                }]
            }
        }]
    });

    let openai_calls = extractors::extract_tool_calls_openai(&openai_response);
    assert_eq!(openai_calls.len(), 1);
    assert_eq!(openai_calls[0].id, "call_123");
    assert_eq!(openai_calls[0].name, "get_weather");
    assert_eq!(openai_calls[0].arguments["location"], "NYC");

    // Test Anthropic format
    let anthropic_response = json!({
        "content": [{
            "type": "tool_use",
            "id": "toolu_123",
            "name": "get_weather",
            "input": { "location": "NYC" }
        }]
    });

    let anthropic_calls = extractors::extract_tool_calls_anthropic(&anthropic_response);
    assert_eq!(anthropic_calls.len(), 1);
    assert_eq!(anthropic_calls[0].id, "toolu_123");
    assert_eq!(anthropic_calls[0].name, "get_weather");
    assert_eq!(anthropic_calls[0].arguments["location"], "NYC");

    // Test OpenAI Responses format
    let responses_response = json!({
        "output": [{
            "type": "message",
            "content": [{
                "type": "function_call",
                "id": "call_456",
                "name": "get_weather",
                "arguments": { "location": "NYC" }
            }]
        }]
    });

    let responses_calls = extractors::extract_tool_calls_responses(&responses_response);
    assert_eq!(responses_calls.len(), 1);
    assert_eq!(responses_calls[0].id, "call_456");
    assert_eq!(responses_calls[0].name, "get_weather");
    assert_eq!(responses_calls[0].arguments["location"], "NYC");
}

/// Tests tool call emission produces correct format for each API type.
#[test]
fn unit_tool_call_emission_all_formats() {
    let call = ToolCall {
        id: "test_123".to_string(),
        name: "test_tool".to_string(),
        arguments: json!({ "arg": "value" }),
    };

    // Test OpenAI emission
    let openai_json = emitters::emit_tool_call_openai(&call);
    assert_eq!(openai_json["id"], "test_123");
    assert_eq!(openai_json["type"], "function");
    assert_eq!(openai_json["function"]["name"], "test_tool");
    // Arguments should be a JSON string in OpenAI format
    let args_str = openai_json["function"]["arguments"].as_str().unwrap();
    assert!(args_str.contains("arg"));

    // Test Anthropic emission
    let anthropic_json = emitters::emit_tool_call_anthropic(&call);
    assert_eq!(anthropic_json["type"], "tool_use");
    assert_eq!(anthropic_json["id"], "test_123");
    assert_eq!(anthropic_json["name"], "test_tool");
    assert_eq!(anthropic_json["input"]["arg"], "value");

    // Test Responses emission
    let responses_json = emitters::emit_tool_call_responses(&call);
    assert_eq!(responses_json["type"], "function_call");
    assert_eq!(responses_json["id"], "test_123");
    assert_eq!(responses_json["name"], "test_tool");
    assert_eq!(responses_json["arguments"]["arg"], "value");
}

/// Tests system prompt extraction from OpenAI Chat messages array.
#[test]
fn unit_system_prompt_extraction_openai_chat() {
    let payload = json!({
        "messages": [
            {
                "role": "system",
                "content": "You are a helpful assistant."
            },
            {
                "role": "user",
                "content": "Hello"
            }
        ]
    });

    let system = extractors::extract_system_prompt(&payload, types::ApiFormat::OpenAIChat);
    assert_eq!(system, Some("You are a helpful assistant.".to_string()));
}

/// Tests multiple system/developer messages are concatenated properly.
#[test]
fn unit_system_prompt_extraction_openai_chat_multiple() {
    let payload = json!({
        "messages": [
            {
                "role": "system",
                "content": "First system message."
            },
            {
                "role": "developer",
                "content": "Developer instructions."
            },
            {
                "role": "user",
                "content": "Hello"
            }
        ]
    });

    let system = extractors::extract_system_prompt(&payload, types::ApiFormat::OpenAIChat);
    assert_eq!(
        system,
        Some("First system message.\nDeveloper instructions.".to_string())
    );
}

/// Tests system prompt extraction from Anthropic top-level system field.
#[test]
fn unit_system_prompt_extraction_anthropic() {
    let payload = json!({
        "system": "You are a helpful assistant.",
        "messages": []
    });

    let system = extractors::extract_system_prompt(&payload, types::ApiFormat::Anthropic);
    assert_eq!(system, Some("You are a helpful assistant.".to_string()));
}

/// Tests system prompt extraction from Responses instructions field.
#[test]
fn unit_system_prompt_extraction_responses() {
    let payload = json!({
        "instructions": "You are a helpful assistant.",
        "input": []
    });

    let system = extractors::extract_system_prompt(&payload, types::ApiFormat::OpenAIResponses);
    assert_eq!(system, Some("You are a helpful assistant.".to_string()));
}

/// Verifies None is returned when no system prompt is present.
#[test]
fn unit_system_prompt_extraction_none() {
    let payload = json!({
        "messages": [
            {
                "role": "user",
                "content": "Hello"
            }
        ]
    });

    let system = extractors::extract_system_prompt(&payload, types::ApiFormat::OpenAIChat);
    assert_eq!(system, None);
}

/// Verifies multiple tool definitions are extracted correctly.
#[test]
fn unit_multiple_tools_extraction() {
    let payload = json!({
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "tool1",
                    "parameters": { "type": "object" }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "tool2",
                    "description": "Second tool",
                    "parameters": { "type": "object" }
                }
            }
        ]
    });

    let tools = extractors::extract_tools_openai(&payload);
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "tool1");
    assert_eq!(tools[1].name, "tool2");
    assert_eq!(tools[1].description, Some("Second tool".to_string()));
}

/// Tests Usage struct correctly calculates total tokens.
#[test]
fn unit_usage_calculation() {
    let usage = types::Usage::new(100, 50);
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 50);
    assert_eq!(usage.total_tokens(), 150);
}

/// Tests ApiFormat returns correct human-readable names.
#[test]
fn unit_api_format_name() {
    assert_eq!(types::ApiFormat::OpenAIChat.name(), "OpenAI Chat");
    assert_eq!(types::ApiFormat::OpenAIResponses.name(), "OpenAI Responses");
    assert_eq!(types::ApiFormat::Anthropic.name(), "Anthropic Messages");
}

/// Tests ToolResult success and error constructors set fields correctly.
#[test]
fn unit_tool_result_creation() {
    let success = types::ToolResult::success("call_123".to_string(), "Result".to_string());
    assert!(!success.is_error);
    assert_eq!(success.call_id, "call_123");
    assert_eq!(success.output, "Result");

    let error = types::ToolResult::error("call_456".to_string(), "Error".to_string());
    assert!(error.is_error);
    assert_eq!(error.call_id, "call_456");
    assert_eq!(error.output, "Error");
}
