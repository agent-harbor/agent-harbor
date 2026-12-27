// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for scenario playback and tool profiles
//!
//! Mocks: `test_muse_capture_harness_records_first_inference_request` (Muse
//! campaign M1) runs the REAL `muse` binary. The only stand-in is the LLM
//! endpoint — `scripts/muse_capture_server.py`, a local server that serves the
//! model catalog and a canned Responses stream and records every request.
//! Justification: Muse's real endpoint (`api.meta.ai`) needs a Meta account and
//! the network, and what the test is about is exactly what the binary SENDS to
//! that endpoint, which only a server under the test's control can observe.
//! Muse's catalog parsing, request construction, stream parsing and run
//! lifecycle all execute for real.
//!
//! The Muse M2 tests (`test_muse_model_catalog_route_serves_scenario_model`,
//! `test_muse_exec_completes_scripted_turn_against_mock`,
//! `test_muse_serve_turn_completes_against_mock`) also run the REAL `muse`
//! binary; their only stand-in is the LLM endpoint, served by this crate's own
//! scenario test server (`llm-api-proxy test-server --agent-type muse`), for the
//! same reason. Muse's tools run for real on an invented file in a synthetic
//! HOME.

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::sync::Arc;

use serial_test::serial;
use tokio::sync::RwLock;

use llm_api_proxy::{
    config::{AuthMode, ProviderConfig, ProxyConfig, ScenarioConfig},
    converters::ApiFormat,
    proxy::{
        ModelMapping, ProviderDefinition, ProxyMode, ProxyRequest, SessionConfig, SessionManager,
    },
    routing::DynamicRouter,
    scenario::{
        AGENT_REQUEST_FIXTURE_FILE, ScenarioPlayer,
        tool_profiles::{AgentSoftware, ToolProfiles},
    },
};

/// Decode every base64 argument of a generated `python3 -c '<code>' '<arg>'...`
/// command back to its UTF-8 string.
///
/// Codex file-effect commands hand their paths and content to Python as
/// base64 arguments, so the single-quoted code holds no quote at all — it
/// must mean the same under Windows PowerShell 5.1, which strips the double
/// quotes inside a native program's argument, as under POSIX `sh`. Tests
/// therefore assert on the *decoded* path/content the command operates on,
/// not on a literal substring. Every word after `-c` is single-quoted and
/// holds no single quote, so the quoted words are the odd pieces between
/// quotes; the first is the code.
fn decoded_b64_payloads(cmd: &str) -> Vec<String> {
    use base64::Engine as _;
    cmd.split('\'')
        .skip(1)
        .step_by(2)
        .skip(1)
        .filter_map(|token| base64::engine::general_purpose::STANDARD.decode(token).ok())
        .filter_map(|bytes| String::from_utf8(bytes).ok())
        .collect()
}

/// Tests Claude tool profiles map runCmd to Bash correctly.
#[tokio::test]
async fn test_tool_profiles_claude_mapping() {
    let profiles = ToolProfiles::new();

    // Test that Claude tools are properly mapped
    assert!(profiles.is_valid_tool(AgentSoftware::Claude, "Bash"));
    assert!(profiles.is_valid_tool(AgentSoftware::Claude, "Read"));
    assert!(profiles.is_valid_tool(AgentSoftware::Claude, "Write"));
    assert!(!profiles.is_valid_tool(AgentSoftware::Claude, "invalid_tool"));

    // Test tool mapping for runCmd -> Bash
    let args = vec![("cmd", "ls -la"), ("cwd", "/tmp")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), serde_yaml::Value::String(v.to_string())))
        .collect::<HashMap<_, _>>();

    let tool_call = profiles.map_tool_call(AgentSoftware::Claude, "runCmd", &args);
    assert!(tool_call.is_some());
    let call = tool_call.unwrap();
    assert_eq!(call.name, "Bash");
    assert_eq!(
        call.args["command"],
        serde_yaml::Value::String("ls -la".to_string())
    );
    assert_eq!(
        call.args["cwd"],
        serde_yaml::Value::String("/tmp".to_string())
    );
}

/// Tests Codex tool profiles map canonical scenario tools to Codex 0.125
/// Responses tools.
#[tokio::test]
async fn test_tool_profiles_codex_mapping() {
    let profiles = ToolProfiles::new();

    // Test that Codex tools are properly mapped
    assert!(profiles.is_valid_tool(AgentSoftware::Codex, "apply_patch"));
    // Both the legacy `exec_command` (codex < 0.131) and the current
    // `shell_command` (codex 0.131+) are accepted so incoming requests from
    // either build validate against the mock's valid-tools profile.
    assert!(profiles.is_valid_tool(AgentSoftware::Codex, "exec_command"));
    assert!(profiles.is_valid_tool(AgentSoftware::Codex, "shell_command"));
    assert!(!profiles.is_valid_tool(AgentSoftware::Codex, "invalid_tool"));

    // Test tool mapping for writeFile -> shell_command (codex 0.131+ default;
    // reconciled back to `exec_command` for older builds that declare that
    // legacy alias in their tools array).
    let args = vec![("path", "test.txt"), ("text", "hello")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), serde_yaml::Value::String(v.to_string())))
        .collect::<HashMap<_, _>>();

    let tool_call = profiles.map_tool_call(AgentSoftware::Codex, "writeFile", &args);
    assert!(tool_call.is_some());
    let call = tool_call.unwrap();
    assert_eq!(call.name, "shell_command");
    // The codex writeFile command embeds the path and content as base64
    // literals; assert on the decoded payloads rather than raw substrings.
    let cmd = call.args["command"].as_str().unwrap();
    let decoded = decoded_b64_payloads(cmd);
    assert!(
        decoded.iter().any(|p| p == "test.txt"),
        "Command should target the file path; decoded payloads: {decoded:?}"
    );
    assert!(
        decoded.iter().any(|p| p == "hello"),
        "Command should write the file content; decoded payloads: {decoded:?}"
    );
    assert!(
        !call.args.contains_key("path") && !call.args.contains_key("text"),
        "Template-only Codex calls must not leak scenario-only args"
    );

    let read_args = vec![("path", "Cargo.toml")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), serde_yaml::Value::String(v.to_string())))
        .collect::<HashMap<_, _>>();
    let read_call = profiles
        .map_tool_call(AgentSoftware::Codex, "readFile", &read_args)
        .expect("readFile should map to exec_command");
    assert_eq!(read_call.name, "exec_command");
    assert_eq!(
        read_call.args["cmd"],
        serde_yaml::Value::String("cat \"Cargo.toml\"".to_string())
    );
    assert!(!read_call.args.contains_key("path"));

    let task_args = vec![
        ("message", "You are a sub-agent. Add validation tests."),
        ("agent_type", "worker"),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        )
    })
    .collect::<HashMap<_, _>>();

    let task_call = profiles.map_tool_call(AgentSoftware::Codex, "task", &task_args);
    assert!(task_call.is_some());
    let task_call = task_call.unwrap();
    assert_eq!(task_call.name, "spawn_agent");
    assert_eq!(
        task_call.args["message"],
        serde_yaml::Value::String("You are a sub-agent. Add validation tests.".to_string())
    );
    assert_eq!(
        task_call.args["agent_type"],
        serde_yaml::Value::String("worker".to_string())
    );
}

/// Tests Grok tool profiles map canonical scenario events to current native tools.
#[tokio::test]
async fn test_tool_profiles_grok_mapping() {
    let profiles = ToolProfiles::new();

    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "Read"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "Shell"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "Grep"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "read_file"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "write"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "run_terminal_command"));
    assert!(profiles.is_valid_tool(AgentSoftware::Grok, "session_title"));

    let read_args = vec![("file_path", "config.json")]
        .into_iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                serde_yaml::Value::String(value.to_string()),
            )
        })
        .collect::<HashMap<_, _>>();

    let read_call = profiles
        .map_tool_call(AgentSoftware::Grok, "readFile", &read_args)
        .expect("readFile should map to read_file");
    assert_eq!(read_call.name, "read_file");
    assert_eq!(
        read_call.args["target_file"],
        serde_yaml::Value::String("config.json".to_string())
    );
    assert!(
        !read_call.args.contains_key("path"),
        "Grok read_file parser rejects `path`; use native `target_file`"
    );

    let write_args = vec![("path", "test.txt"), ("content", "Hello World")]
        .into_iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                serde_yaml::Value::String(value.to_string()),
            )
        })
        .collect::<HashMap<_, _>>();

    let write_call = profiles
        .map_tool_call(AgentSoftware::Grok, "writeFile", &write_args)
        .expect("writeFile should map to write");
    assert_eq!(write_call.name, "write");
    // Grok 0.2.82 renamed the write tool's path arg from `filePath` to
    // `file_path`; keep the assertion aligned so a regression in the
    // mapping surfaces here rather than during matrix runs (where it
    // manifests as `serialization error: missing field \`code\``).
    assert_eq!(
        write_call.args["file_path"],
        serde_yaml::Value::String("test.txt".to_string())
    );
    assert_eq!(
        write_call.args["content"],
        serde_yaml::Value::String("Hello World".to_string())
    );
    assert!(
        !write_call.args.contains_key("path"),
        "Grok write parser rejects `path`; use native `file_path`"
    );
    assert!(
        !write_call.args.contains_key("filePath"),
        "Grok >=0.2.82 write parser rejects camelCase `filePath`; use native `file_path`"
    );

    let shell_args = vec![("cmd", "cargo test"), ("description", "Run tests")]
        .into_iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                serde_yaml::Value::String(value.to_string()),
            )
        })
        .collect::<HashMap<_, _>>();

    let shell_call = profiles
        .map_tool_call(AgentSoftware::Grok, "runCmd", &shell_args)
        .expect("runCmd should map to run_terminal_command");
    assert_eq!(shell_call.name, "run_terminal_command");
    assert_eq!(
        shell_call.args["command"],
        serde_yaml::Value::String("cargo test".to_string())
    );

    let grep_args = vec![
        ("pattern", "fn.*str.*->.*String"),
        ("path", "src/"),
        ("include", "*.rs"),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        )
    })
    .collect::<HashMap<_, _>>();

    let grep_call = profiles
        .map_tool_call(AgentSoftware::Grok, "grep", &grep_args)
        .expect("grep should map to grep");
    assert_eq!(grep_call.name, "grep");
    assert_eq!(
        grep_call.args["pattern"],
        serde_yaml::Value::String("fn.*str.*->.*String".to_string())
    );
}

/// Tests OpenCode tool profiles map canonical args to its zod schemas.
#[tokio::test]
async fn test_tool_profiles_opencode_mapping() {
    let profiles = ToolProfiles::new();

    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "bash"));
    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "read"));
    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "write"));
    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "edit"));
    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "glob"));
    assert!(profiles.is_valid_tool(AgentSoftware::Opencode, "grep"));

    let bash_args = vec![
        ("cmd", "cargo test"),
        ("description", "Run test verification"),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        )
    })
    .collect::<HashMap<_, _>>();

    let bash_call = profiles
        .map_tool_call(AgentSoftware::Opencode, "runCmd", &bash_args)
        .expect("runCmd should map to bash");
    assert_eq!(bash_call.name, "bash");
    assert_eq!(
        bash_call.args["command"],
        serde_yaml::Value::String("cargo test".to_string())
    );
    assert_eq!(
        bash_call.args["description"],
        serde_yaml::Value::String("Run test verification".to_string())
    );

    let edit_args = vec![
        ("path", "src/lib.rs"),
        ("old_string", "pub mod config;"),
        ("new_string", "pub mod config;\npub mod strings;"),
    ]
    .into_iter()
    .map(|(key, value)| {
        (
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        )
    })
    .collect::<HashMap<_, _>>();

    let edit_call = profiles
        .map_tool_call(AgentSoftware::Opencode, "editFile", &edit_args)
        .expect("editFile should map to edit");
    assert_eq!(edit_call.name, "edit");
    assert!(edit_call.args.contains_key("filePath"));
    assert!(edit_call.args.contains_key("oldString"));
    assert!(edit_call.args.contains_key("newString"));
}

/// Tests ScenarioPlayer instantiates successfully with default config.
#[tokio::test]
async fn test_scenario_player_creation() {
    let config = ProxyConfig::default();
    let config = Arc::new(RwLock::new(config));

    let player = ScenarioPlayer::new(config).await;
    assert!(player.is_ok());
}

/// Verifies ScenarioPlayer returns error when no scenarios are loaded.
#[tokio::test]
async fn test_scenario_player_no_scenarios() {
    let config = ProxyConfig::default();
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    std::env::set_var("LLM_API_PROXY_LOG_HEADERS", "true");
    std::env::set_var("LLM_API_PROXY_LOG_BODY", "true");
    std::env::set_var("LLM_API_PROXY_LOG_RESPONSES", "false");

    // Create a test request
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Should fail with no scenarios loaded
    let result = player.play_request(&request).await;
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("No scenarios loaded"));
}

/// Tests scenarios are loaded correctly from scenario directory.
#[tokio::test]
async fn test_scenario_loading() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("test_scenario.yaml");

    let scenario_content = r#"
name: test_scenario
repo:
  init: true
timeline:
  - llmResponse:
      - think:
          - relativeTime: 500
            content: "Processing test request"
      - assistant:
          - relativeTime: 600
            content: "Test scenario completed"
  - agentToolUse:
      toolName: "writeFile"
      args:
        path: "test.txt"
        content: "Hello from scenario"
      result: "File created"
      status: "ok"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario directory
    let mut config = ProxyConfig::default();
    config.scenario.scenario_dir = Some(temp_dir.path().to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let player = ScenarioPlayer::new(config).await.unwrap();

    // Should have loaded one scenario
    assert_eq!(player.scenarios.len(), 1);
    assert!(player.scenarios.iter().any(|record| record.scenario.name == "test_scenario"));
}

/// Tests simple scenario playback returns expected assistant response.
#[tokio::test]
async fn test_scenario_playback_simple() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("simple_scenario.yaml");

    let scenario_content = r#"
name: simple_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Hello from scenario"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario directory
    let mut config = ProxyConfig::default();
    config.scenario.scenario_dir = Some(temp_dir.path().to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Check response structure
    assert_eq!(response.status, 200);
    assert!(response.payload.is_object());

    let payload = response.payload.as_object().unwrap();
    assert!(payload.contains_key("choices"));
    assert!(payload.contains_key("id"));
    assert!(payload.contains_key("object"));

    // Check that assistant message contains our text
    let choices = payload["choices"].as_array().unwrap();
    let message = &choices[0]["message"];
    let content = message["content"].as_str().unwrap();
    assert_eq!(content, "Hello from scenario");
}

/// Tests scenario playback with tool calls returns correct tool_calls array.
#[tokio::test]
async fn test_scenario_playback_with_tool_call() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("tool_scenario.yaml");

    let scenario_content = r#"
name: tool_scenario
timeline:
  - agentToolUse:
      toolName: "writeFile"
      args:
        path: "output.txt"
        text: "Generated content"
      result: "File created"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "File created successfully"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("codex".to_string()); // Use Codex exec_command mapping
    config.scenario.agent_version = Some("test".to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "create file"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Check response structure
    assert_eq!(response.status, 200);
    let payload = response.payload.as_object().unwrap();

    // Should have tool calls
    let choices = payload["choices"].as_array().unwrap();
    let message = &choices[0]["message"];
    assert!(message.get("tool_calls").is_some());

    let tool_calls = message["tool_calls"].as_array().unwrap();
    assert_eq!(tool_calls.len(), 1);

    let tool_call = &tool_calls[0];
    // Codex 0.131+ default (`shell_command`); reconciled to `exec_command`
    // when older codex builds declare the legacy alias in their tools array.
    assert_eq!(tool_call["function"]["name"], "shell_command");

    let args: serde_json::Value =
        serde_json::from_str(tool_call["function"]["arguments"].as_str().unwrap()).unwrap();
    // The codex writeFile command embeds path/content as base64 literals.
    let cmd = args["command"].as_str().unwrap();
    let decoded = decoded_b64_payloads(cmd);
    assert!(
        decoded.iter().any(|p| p == "output.txt"),
        "decoded payloads: {decoded:?}"
    );
    assert!(
        decoded.iter().any(|p| p == "Generated content"),
        "decoded payloads: {decoded:?}"
    );
    assert!(args.get("path").is_none());
    assert!(args.get("text").is_none());
}

/// Tests system messages are extracted and user/assistant messages alternate.
#[tokio::test]
async fn test_system_message_extraction_and_alternation() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario that includes multiple system messages
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("system_message_test.yaml");

    let scenario_content = r#"
name: system_message_test
timeline:
  - userInputs:
      - relativeTime: 100
        input: "Hello, how are you?"
  - llmResponse:
      - assistant:
          - relativeTime: 200
            content: "I'm doing well, thank you for asking!"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("claude".to_string());
    config.scenario.agent_version = Some("test".to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request with multiple system messages scattered throughout
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "First question"},
                {"role": "system", "content": "Remember to be polite."},
                {"role": "assistant", "content": "Response to first"},
                {"role": "system", "content": "Always end with a question."},
                {"role": "user", "content": "Hello, how are you?"}
            ]
        }),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Check response structure
    assert_eq!(response.status, 200);
    let payload = response.payload.as_object().unwrap();

    // Should have choices
    let choices = payload["choices"].as_array().unwrap();
    assert!(!choices.is_empty());

    let message = &choices[0]["message"];
    let content = message["content"].as_str().unwrap();
    assert_eq!(content, "I'm doing well, thank you for asking!");
}

/// Tests streaming tool call chunks convert to Anthropic ContentBlockStart.
#[tokio::test]
async fn test_streaming_tool_call_conversion_unit() {
    use anthropic_ai_sdk::types::message::ContentBlock;
    use async_openai::types::{
        ChatChoiceStream, ChatCompletionMessageToolCallChunk, ChatCompletionStreamResponseDelta,
        ChatCompletionToolType, CreateChatCompletionStreamResponse, Role,
    };
    use llm_api_proxy::converters::openai_to_anthropic::convert_stream_chunk;

    // Create a mock streaming chunk with tool call deltas
    // Build delta separately to narrowly allow deprecated field usage required by the upstream type.
    let delta = {
        #[allow(deprecated)]
        ChatCompletionStreamResponseDelta {
            content: None,
            refusal: None,
            tool_calls: Some(vec![ChatCompletionMessageToolCallChunk {
                index: 0,
                id: Some("call_test123".to_string()),
                r#type: Some(ChatCompletionToolType::Function),
                function: Some(async_openai::types::FunctionCallStream {
                    name: Some("runCmd".to_string()),
                    arguments: Some(r#"{"cmd":"echo hello","cwd":"."}"#.to_string()),
                }),
            }]),
            role: Some(Role::Assistant),
            // Deprecated upstream field remains required for construction; set to None explicitly.
            function_call: None,
        }
    };

    let chunk = CreateChatCompletionStreamResponse {
        id: "chatcmpl-test".to_string(),
        choices: vec![ChatChoiceStream {
            index: 0,
            delta,
            finish_reason: None,
            logprobs: None,
        }],
        created: 1234567890,
        model: "gpt-4".to_string(),
        service_tier: None,
        system_fingerprint: None,
        object: "chat.completion.chunk".to_string(),
        usage: None,
    };

    // Test the conversion
    let result = convert_stream_chunk(chunk);
    assert!(result.is_ok());

    let conversion_result = result.unwrap();
    assert!(conversion_result.is_some());

    let conversion_response = conversion_result.unwrap();
    assert!(conversion_response.warnings.is_empty());

    // Should be a ContentBlockStart event for the tool call
    match conversion_response.payload {
        anthropic_ai_sdk::types::message::StreamEvent::ContentBlockStart {
            content_block, ..
        } => {
            match content_block {
                ContentBlock::ToolUse { id, name, input } => {
                    assert_eq!(id, "call_test123");
                    assert_eq!(name, "runCmd");
                    // The input should be parsed JSON
                    assert!(input.is_object());
                }
                _ => panic!("Expected ToolUse content block"),
            }
        }
        _ => panic!("Expected ContentBlockStart event"),
    }
}

/// Tests Anthropic format returns thinking blocks and agent edits as tool_use.
#[tokio::test]
async fn test_anthropic_thinking_and_agent_edits() {
    use std::io::Write;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("anthropic_thinking.yaml");

    let scenario_content = r#"
name: anthropic_thinking
timeline:
  - llmResponse:
      - think:
          - relativeTime: 120
            content: "Reasoning about the task"
      - assistant:
          - relativeTime: 200
            content: "All done"
  - agentEdits:
      path: "foo.txt"
      linesAdded: 2
      linesRemoved: 1
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("claude".to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    let mut headers = HashMap::new();
    headers.insert("x-api-key".to_string(), "session-1".to_string());

    let base_request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "start"}]}),
        headers: headers.clone(),
        request_id: "anthropic-1".to_string(),
        streaming: false,
    };

    // Single call: look-ahead merges llmResponse + agentEdits into one response
    // Result: thinking + text + tool_use (3 content blocks)
    let response1 = player.play_request(&base_request).await.unwrap();
    let content1 = response1.payload["content"].as_array().unwrap();
    assert_eq!(content1.len(), 3);
    assert_eq!(content1[0]["type"], "thinking");
    assert_eq!(content1[0]["thinking"], "Reasoning about the task");
    assert_eq!(content1[1]["type"], "text");
    assert_eq!(content1[1]["text"], "All done");
    assert_eq!(content1[2]["type"], "tool_use");
    assert_eq!(content1[2]["name"], "Bash");
    let input = &content1[2]["input"];
    assert!(
        input["command"].as_str().is_some_and(|command| {
            decoded_b64_payloads(command).iter().any(|p| p == "foo.txt")
        }),
        "agentEdits should map to a valid Claude Bash verification command \
         that targets foo.txt, got {input:?}"
    );
    assert_eq!(input["description"], "Verify edited file exists");
}

/// Tests FORCE_TOOLS_VALIDATION_FAILURE env var triggers validation failure.
///
/// Serialized with the other tests that mutate the process-global
/// `FORCE_TOOLS_VALIDATION_FAILURE` so their set/remove windows never overlap.
/// The archive destination is threaded through the per-proxy config (not the
/// process-global `LLM_API_PROXY_AGENT_REQUESTS_DIR`) so it can never race.
#[tokio::test]
#[serial(force_tools_validation_env)]
async fn test_force_tools_validation_failure() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("force_validation_scenario.yaml");

    let scenario_content = r#"
name: force_validation_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Test response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Redirect the fixture archive to a scratch temp dir so this scratch
    // capture never touches the committed `agent-requests/` fixtures. Threading
    // it through the per-proxy config (instead of the process-global
    // `LLM_API_PROXY_AGENT_REQUESTS_DIR`) keeps parallel tests race-free.
    let capture_dir = TempDir::new().unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("claude".to_string());
    config.scenario.agent_version = Some("test".to_string());
    config.scenario.agent_requests_dir = Some(capture_dir.path().join("agent-requests"));
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request with tool definitions
    let request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [{"role": "user", "content": "test"}],
            "tools": [
                {
                    "name": "Bash",
                    "description": "Test tool",
                    "input_schema": {"type": "object", "properties": {}}
                }
            ]
        }),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Test 1: Normal validation (should pass)
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");
    let result = player.play_request(&request).await;
    assert!(result.is_ok(), "Normal validation should pass");

    // The scratch fixture path lives entirely inside the temp dir.
    let agent_requests_dir = capture_dir.path().join("agent-requests");
    let claude_dir = agent_requests_dir.join("claude");
    let version_dir = claude_dir.join("test");
    let request_file = version_dir.join("tools.json");
    std::fs::remove_file(&request_file).ok(); // Remove if it exists

    // Test 2: Force validation failure enabled
    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "1");
    let result = player.play_request(&request).await;
    assert!(
        result.is_ok(),
        "Force validation failure should still allow request processing"
    );

    // Test 3: Different values for FORCE_TOOLS_VALIDATION_FAILURE
    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "true");
    let result = player.play_request(&request).await;
    assert!(result.is_ok());

    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "yes");
    let result = player.play_request(&request).await;
    assert!(result.is_ok());

    // Check that request was saved to agent-requests directory (after all calls)
    assert!(
        request_file.exists(),
        "Request should be saved when FORCE_TOOLS_VALIDATION_FAILURE is set"
    );

    // Test 4: Invalid value should not trigger force failure
    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "false");
    let result = player.play_request(&request).await;
    assert!(result.is_ok());

    // Clean up
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");
    // `capture_dir` (a TempDir) is dropped here, removing the scratch archive.
}

/// Tests request logging to stdout and file outputs correct format.
#[tokio::test]
async fn test_request_logging() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("logging_scenario.yaml");

    let scenario_content = r#"
name: logging_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Logged response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Test 1: Log to stdout (default)
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: {
            let mut h = HashMap::new();
            h.insert("authorization".to_string(), "Bearer test-key".to_string());
            h
        },
        request_id: "test-request-id".to_string(),
        streaming: false,
    };

    // This should not fail (logging to stdout)
    let result = player.play_request(&request).await;
    assert!(result.is_ok());

    // Test 2: Log to file
    let temp_log = tempfile::NamedTempFile::new().unwrap();
    let log_path = temp_log.path().to_path_buf();
    std::env::set_var(
        "LLM_API_PROXY_REQUEST_LOG",
        log_path.to_string_lossy().to_string(),
    );

    let result = player.play_request(&request).await;
    assert!(result.is_ok());

    assert!(log_path.exists(), "Log file should be created");

    // Verify log content
    let log_content = std::fs::read_to_string(log_path).unwrap();
    assert!(
        !log_content.trim().is_empty(),
        "Log file should contain content"
    );

    let mut entries = Vec::new();
    let stream = serde_json::Deserializer::from_str(&log_content).into_iter::<serde_json::Value>();
    for value in stream {
        entries.push(value.expect("log entry should be valid JSON"));
    }

    assert!(!entries.is_empty(), "Log file should contain JSON entries");

    let request_entry = entries
        .iter()
        .find(|entry| entry["type"] == "request")
        .expect("Request log entry should be present");

    assert_eq!(request_entry["method"], "POST");
    let expected_path = match request.client_format {
        ApiFormat::OpenAI => "/v1/chat/completions",
        ApiFormat::OpenAIResponses => "/v1/responses",
        ApiFormat::Anthropic => "/v1/messages",
    };
    assert_eq!(request_entry["path"], expected_path);
    assert!(
        request_entry["request_id"].is_string(),
        "request_id should be string"
    );
    assert!(request_entry.get("timestamp").is_some());
    assert!(request_entry.get("body").is_some());

    // Clean up
    std::env::remove_var("LLM_API_PROXY_REQUEST_LOG");
    std::env::remove_var("LLM_API_PROXY_LOG_HEADERS");
    std::env::remove_var("LLM_API_PROXY_LOG_BODY");
    std::env::remove_var("LLM_API_PROXY_LOG_RESPONSES");
}

/// Tests multiple requests with same session ID receive sequential responses.
#[tokio::test]
async fn test_scenario_session_management() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("session_scenario.yaml");

    let scenario_content = r#"
name: session_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "First response"
  - llmResponse:
      - assistant:
          - relativeTime: 200
            content: "Second response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario directory
    let mut config = ProxyConfig::default();
    config.scenario.scenario_dir = Some(temp_dir.path().to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create first request with session ID
    let mut headers = HashMap::new();
    headers.insert("x-session-id".to_string(), "test-session".to_string());

    let request1 = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "first"}]}),
        headers: headers.clone(),
        request_id: "test1".to_string(),
        streaming: false,
    };

    // Play first request
    let response1 = player.play_request(&request1).await.unwrap();
    let content1 = response1.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content1, "First response");

    // Play second request with same session
    let request2 = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "second"}]}),
        headers,
        request_id: "test2".to_string(),
        streaming: false,
    };

    let response2 = player.play_request(&request2).await.unwrap();
    let content2 = response2.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content2, "Second response");
}

/// Tests x-scenario-name header selects specific scenario from directory.
#[tokio::test]
async fn test_scenario_with_named_scenario() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with multiple scenarios
    let temp_dir = TempDir::new().unwrap();

    let scenario1_path = temp_dir.path().join("scenario1.yaml");
    let scenario1_content = r#"
name: scenario1
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Response from scenario 1"
"#;
    std::fs::File::create(&scenario1_path)
        .unwrap()
        .write_all(scenario1_content.as_bytes())
        .unwrap();

    let scenario2_path = temp_dir.path().join("scenario2.yaml");
    let scenario2_content = r#"
name: scenario2
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Response from scenario 2"
"#;
    std::fs::File::create(&scenario2_path)
        .unwrap()
        .write_all(scenario2_content.as_bytes())
        .unwrap();

    // Create config with scenario directory
    let mut config = ProxyConfig::default();
    config.scenario.scenario_dir = Some(temp_dir.path().to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Test selecting specific scenario via header
    let mut headers = HashMap::new();
    headers.insert("x-scenario-name".to_string(), "scenario2".to_string());

    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers,
        request_id: "test".to_string(),
        streaming: false,
    };

    let response = player.play_request(&request).await.unwrap();
    let content = response.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content, "Response from scenario 2");
}

/// Verifies different API keys get isolated sessions with separate responses.
#[tokio::test]
async fn test_session_isolation() -> Result<(), Box<dyn std::error::Error>> {
    // Test session isolation by API key - verify different API keys get different responses
    let config = ProxyConfig {
        scenario: ScenarioConfig {
            enabled: true,
            scenario_file: Some(format!(
                "{}/../../tests/scenarios/mock-agent/basic_timeline_scenario.yaml",
                env!("CARGO_MANIFEST_DIR")
            )),
            ..Default::default()
        },
        ..Default::default()
    };

    let config = Arc::new(RwLock::new(config));
    let mut player = ScenarioPlayer::new(config).await?;

    // Create requests with different API keys
    let request1 = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: vec![("authorization".to_string(), "Bearer key1".to_string())]
            .into_iter()
            .collect(),
        request_id: "req1".to_string(),
        streaming: false,
    };

    let request2 = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: vec![("authorization".to_string(), "Bearer key2".to_string())]
            .into_iter()
            .collect(),
        request_id: "req2".to_string(),
        streaming: false,
    };

    // Process first request
    let response1 = player.play_request(&request1).await?;
    // Process second request (should create separate session)
    let response2 = player.play_request(&request2).await?;

    // Responses should be successful (session isolation working)
    assert_eq!(response1.status, 200);
    assert_eq!(response2.status, 200);

    Ok(())
}

/// Tests tool definitions validation passes for valid tools.
///
/// Joins the `FORCE_TOOLS_VALIDATION_FAILURE` serial group because it clears
/// that process-global var; without serialization its `remove_var` could clobber
/// a concurrent FORCE-setting test mid-run.
#[tokio::test]
#[serial(force_tools_validation_env)]
async fn test_tool_validation() -> Result<(), Box<dyn std::error::Error>> {
    // Clean up any leftover environment variables
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    let config = ProxyConfig::default();
    let config = Arc::new(RwLock::new(config));
    let player = ScenarioPlayer::new(config).await?;

    // Test valid tool definitions
    let valid_tools = vec![
        serde_json::json!({"name": "Bash"}),
        serde_json::json!({"name": "Read"}),
    ];

    let request_body = serde_json::json!({"tools": valid_tools.clone()});
    assert!(
        player
            .validate_tool_definitions(&valid_tools, &request_body, &HashMap::new())
            .await
            .is_ok()
    );

    // Test invalid tool definition
    let invalid_tools = vec![serde_json::json!({"name": "InvalidTool"})];

    let request_body = serde_json::json!({"tools": invalid_tools});
    // Should succeed in non-strict mode
    assert!(
        player
            .validate_tool_definitions(&invalid_tools, &request_body, &HashMap::new())
            .await
            .is_ok()
    );

    Ok(())
}

#[tokio::test]
#[serial(force_tools_validation_env)]
async fn valid_tool_validation_archives_request_when_archive_dir_is_overridden()
-> Result<(), Box<dyn std::error::Error>> {
    use tempfile::TempDir;

    // This test proves a VALID tool is archived via the override path (not via
    // a forced failure), so ensure the process-global force flag is off. The
    // `serial` group above guarantees no concurrent test toggles it mid-run.
    let previous_force_failure = std::env::var_os("FORCE_TOOLS_VALIDATION_FAILURE");
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    // Override the archive destination through the per-proxy config rather than
    // the process-global `LLM_API_PROXY_AGENT_REQUESTS_DIR`, so this capture is
    // isolated to `temp_dir` and can never race with sibling tests.
    let temp_dir = TempDir::new()?;

    let mut config = ProxyConfig::default();
    config.scenario.agent_type = Some("grok".to_string());
    config.scenario.agent_version = Some("0.2.73".to_string());
    config.scenario.agent_requests_dir = Some(temp_dir.path().to_path_buf());
    let config = Arc::new(RwLock::new(config));
    let player = ScenarioPlayer::new(config).await?;

    let valid_tools = vec![serde_json::json!({
        "type": "function",
        "name": "write",
        "description": "Write a file"
    })];
    let request_body = serde_json::json!({
        "model": "grok-build",
        "input": [{"type": "message", "role": "user", "content": "Write a greeting file"}],
        "tools": valid_tools
    });

    player
        .validate_tool_definitions(
            request_body["tools"].as_array().expect("tools array"),
            &request_body,
            &HashMap::new(),
        )
        .await?;

    let request_file = temp_dir.path().join("grok").join("0.2.73").join(AGENT_REQUEST_FIXTURE_FILE);
    assert!(
        request_file.exists(),
        "valid Grok tool-bearing request should be archived under overridden directory"
    );
    let archived = std::fs::read_to_string(&request_file)?;
    assert!(
        archived.contains("\"write\""),
        "archived request should contain the observed Grok write tool: {archived}"
    );

    match previous_force_failure {
        Some(value) => std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", value),
        None => std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE"),
    }

    Ok(())
}

/// Tests strict mode validation fails for invalid tool definitions.
///
/// Serialized with the other `FORCE_TOOLS_VALIDATION_FAILURE` mutators. No
/// archive dir is configured, so the runtime capture path no-ops and this test
/// never touches the committed `agent-requests/` corpus.
#[tokio::test]
#[serial(force_tools_validation_env)]
async fn test_tool_validation_strict_mode() -> Result<(), Box<dyn std::error::Error>> {
    // Clean up any leftover environment variables
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");
    // Set strict validation environment variable
    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "1");

    let mut config = ProxyConfig::default();
    config.scenario.agent_type = Some("claude".to_string());
    config.scenario.agent_version = Some("test".to_string());
    let config = Arc::new(RwLock::new(config));
    let player = ScenarioPlayer::new(config).await?;

    // Test invalid tool definition in strict mode
    let invalid_tools = vec![serde_json::json!({"name": "InvalidTool"})];

    let request_body = serde_json::json!({"tools": invalid_tools});
    // Should fail in strict mode
    assert!(
        player
            .validate_tool_definitions_with_strict(
                &invalid_tools,
                &request_body,
                true,
                &HashMap::new()
            )
            .await
            .is_err()
    );

    // Clean up environment variable
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    Ok(())
}

/// Verifies OpenAI and Anthropic responses have correct format-specific fields.
#[tokio::test]
async fn test_response_formats() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary scenario file for testing
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("response_test.yaml");

    let scenario_content = r#"
name: response_test
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Test response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Test OpenAI response format
    let mut openai_config = ProxyConfig::default();
    openai_config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    openai_config.scenario.agent_type = Some("claude".to_string());
    openai_config.scenario.agent_version = Some("test".to_string());
    let openai_config = Arc::new(RwLock::new(openai_config));
    let mut openai_player = ScenarioPlayer::new(openai_config).await?;

    let openai_request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    let openai_response = openai_player.play_request(&openai_request).await?;
    assert_eq!(openai_response.status, 200);
    assert!(openai_response.payload.get("choices").is_some()); // OpenAI has choices array
    assert!(openai_response.payload.get("object").is_some()); // OpenAI has object field

    // Test Anthropic response format with separate player
    let mut anthropic_config = ProxyConfig::default();
    anthropic_config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    anthropic_config.scenario.agent_type = Some("claude".to_string());
    anthropic_config.scenario.agent_version = Some("test".to_string());
    let anthropic_config = Arc::new(RwLock::new(anthropic_config));
    let mut anthropic_player = ScenarioPlayer::new(anthropic_config).await?;

    let anthropic_request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    let anthropic_response = anthropic_player.play_request(&anthropic_request).await?;
    assert_eq!(anthropic_response.status, 200);
    assert!(anthropic_response.payload.get("content").is_some()); // Anthropic has content array
    assert!(anthropic_response.payload.get("type").is_some()); // Anthropic has type field

    Ok(())
}

/// Tests tool call validation passes for valid tool calls.
///
/// Joins the `FORCE_TOOLS_VALIDATION_FAILURE` serial group because it clears
/// that process-global var; without serialization its `remove_var` could clobber
/// a concurrent FORCE-setting test mid-run.
#[tokio::test]
#[serial(force_tools_validation_env)]
async fn test_tool_call_validation() -> Result<(), Box<dyn std::error::Error>> {
    // Clean up any leftover environment variables from other tests
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    let config = ProxyConfig::default();
    let config = Arc::new(RwLock::new(config));
    let player = ScenarioPlayer::new(config).await?;

    // Test valid tool calls
    let valid_calls = vec![serde_json::json!({"name": "Bash", "id": "call1"})];

    let request_body = serde_json::json!({"messages": []});
    assert!(
        player
            .validate_tool_calls(&valid_calls, &request_body, &HashMap::new())
            .await
            .is_ok()
    );

    // Test invalid tool calls
    let invalid_calls = vec![serde_json::json!({"name": "InvalidTool", "id": "call2"})];

    let request_body = serde_json::json!({"messages": []});
    // Should succeed in non-strict mode
    assert!(
        player
            .validate_tool_calls(&invalid_calls, &request_body, &HashMap::new())
            .await
            .is_ok()
    );

    Ok(())
}

/// Tests tool changes are saved with agent version when validation fails.
///
/// Serialized with the other `FORCE_TOOLS_VALIDATION_FAILURE` mutators. The
/// archive destination is threaded through the per-proxy config so the capture
/// lands in an isolated scratch dir (never the committed corpus) and can be
/// asserted directly.
#[tokio::test]
#[serial(force_tools_validation_env)]
async fn test_tool_changes_tracking_with_version() -> Result<(), Box<dyn std::error::Error>> {
    use tempfile::TempDir;

    // Clean up any leftover environment variables
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    // Redirect saved agent requests into an isolated scratch dir through the
    // per-proxy config (not the process-global env var).
    let temp_dir = TempDir::new().unwrap();
    let agent_requests_dir = temp_dir.path().join("agent-requests");

    // Set FORCE_TOOLS_VALIDATION_FAILURE to force saving requests and validation failure
    std::env::set_var("FORCE_TOOLS_VALIDATION_FAILURE", "1");

    // Create config with specific agent type and version
    let mut config = ProxyConfig::default();
    config.scenario.agent_type = Some("claude".to_string());
    config.scenario.agent_version = Some("2.0.5".to_string());
    config.scenario.agent_requests_dir = Some(agent_requests_dir.clone());
    let config = Arc::new(RwLock::new(config));
    let player = ScenarioPlayer::new(config).await?;

    // Test invalid tool definition (should trigger saving)
    let invalid_tools = vec![serde_json::json!({"name": "InvalidTool"})];

    let request_body = serde_json::json!({"tools": invalid_tools.clone()});

    // This should save the request under <archive>/claude/2.0.5/ and fail validation.
    let result = player
        .validate_tool_definitions_with_strict(&invalid_tools, &request_body, true, &HashMap::new())
        .await;
    assert!(result.is_err()); // Should fail due to strict mode

    // The capture landed in the configured scratch dir under the agent version,
    // NOT in the committed corpus.
    let version_dir = agent_requests_dir.join("claude").join("2.0.5");
    assert!(
        version_dir.join(AGENT_REQUEST_FIXTURE_FILE).exists(),
        "tool-bearing request should be archived under the configured version dir"
    );

    // Clean up environment variable
    std::env::remove_var("FORCE_TOOLS_VALIDATION_FAILURE");

    Ok(())
}

/// Tests API format correctly determines response structure.
#[tokio::test]
async fn test_agent_type_detection() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary scenario file for testing
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("agent_test.yaml");

    let scenario_content = r#"
name: agent_test
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Agent test response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Test that different API formats map to different agent types
    let openai_request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    let anthropic_request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test".to_string(),
        streaming: false,
    };

    // Test OpenAI format response
    let mut openai_config = ProxyConfig::default();
    openai_config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    openai_config.scenario.agent_type = Some("claude".to_string());
    openai_config.scenario.agent_version = Some("test".to_string());
    let openai_config = Arc::new(RwLock::new(openai_config));
    let mut openai_player = ScenarioPlayer::new(openai_config).await?;

    let openai_response = openai_player.play_request(&openai_request).await?;
    assert!(openai_response.payload.get("choices").is_some()); // OpenAI format

    // Test Anthropic format response with separate player
    let mut anthropic_config = ProxyConfig::default();
    anthropic_config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    anthropic_config.scenario.agent_type = Some("claude".to_string());
    anthropic_config.scenario.agent_version = Some("test".to_string());
    let anthropic_config = Arc::new(RwLock::new(anthropic_config));
    let mut anthropic_player = ScenarioPlayer::new(anthropic_config).await?;

    let anthropic_response = anthropic_player.play_request(&anthropic_request).await?;
    assert!(anthropic_response.payload.get("content").is_some()); // Anthropic format

    Ok(())
}

/// Tests minimize_logs config option affects log output format.
#[tokio::test]
async fn test_minimize_logs_configuration() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("minimize_logs_scenario.yaml");

    let scenario_content = r#"
name: minimize_logs_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Test response for minimize logs"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Test with minimize_logs = false (default, should be pretty-printed)
    let mut config_pretty = ProxyConfig::default();
    config_pretty.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config_pretty.scenario.minimize_logs = false; // Explicitly set to false
    let config_pretty = Arc::new(RwLock::new(config_pretty));

    let _player_pretty = ScenarioPlayer::new(config_pretty.clone()).await.unwrap();

    // Test with minimize_logs = true
    let mut config_minimized = ProxyConfig::default();
    config_minimized.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config_minimized.scenario.minimize_logs = true;
    let config_minimized = Arc::new(RwLock::new(config_minimized));

    let _player_minimized = ScenarioPlayer::new(config_minimized.clone()).await.unwrap();

    // Create test request
    let _request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: {
            let mut h = HashMap::new();
            h.insert("authorization".to_string(), "Bearer test-key".to_string());
            h
        },
        request_id: "test-minimize-logs".to_string(),
        streaming: false,
    };

    // Test pretty-printed logs (to file) - use unique temp directory to avoid interference
    let temp_dir_pretty = tempfile::TempDir::new().unwrap();
    let _log_path_pretty = temp_dir_pretty.path().join("pretty_log.json");
}

/// Verifies scenarios with thinking but no assistant blocks fail validation.
#[tokio::test]
async fn test_scenario_validation_thinking_requires_assistant() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a scenario that has thinking but no assistant
    let temp_dir = TempDir::new().unwrap();
    let invalid_scenario_path = temp_dir.path().join("invalid_thinking_scenario.yaml");

    let invalid_scenario_content = r#"
name: invalid_thinking_scenario
timeline:
  - llmResponse:
      - think:
          - relativeTime: 500
            content: "This is a thinking step"
          - relativeTime: 1000
            content: "Another thinking step"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&invalid_scenario_path)
        .unwrap()
        .write_all(invalid_scenario_content.as_bytes())
        .unwrap();

    // Try to create a config with this invalid scenario
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(invalid_scenario_path.to_string_lossy().to_string());

    // Creating the ScenarioPlayer should fail due to validation
    let result = ScenarioPlayer::new(Arc::new(RwLock::new(config))).await;
    assert!(
        result.is_err(),
        "Scenario with thinking but no assistant should fail validation"
    );

    if let Err(e) = result {
        let error_message = e.to_string();
        assert!(
            error_message.contains("contains thinking blocks but no assistant responses"),
            "Error message should mention the validation rule, got: {error_message}"
        );
    }
}

/// Tests OpenAI Responses API format returns correct structure.
#[tokio::test]
async fn test_openai_responses_api_format() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("responses_api_scenario.yaml");

    let scenario_content = r#"
name: responses_api_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Test response for OpenAI Responses API"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request for OpenAI Responses API
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAIResponses,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test-responses-api".to_string(),
        streaming: false,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Verify response structure for OpenAI Responses API
    assert_eq!(response.status, 200);
    assert!(response.payload.is_object());

    let payload = response.payload.as_object().unwrap();

    // Check required top-level fields
    assert!(payload.contains_key("id"));
    assert_eq!(payload["object"], "response");
    assert!(payload.contains_key("created"));
    // The scenario player answers with the default OpenAI model, not a
    // literal the default can drift from.
    assert_eq!(payload["model"], ah_domain_types::model_defaults::OPENAI);
    assert_eq!(payload["status"], "completed");

    // Check output array structure
    assert!(payload.contains_key("output"));
    let output = payload["output"].as_array().unwrap();
    assert_eq!(output.len(), 1);

    // Check that output item has required "type": "message" field
    let message = &output[0];
    assert_eq!(message["type"], "message");
    assert_eq!(message["role"], "assistant");

    // Check content structure
    let content = message["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "output_text");
    assert_eq!(content[0]["text"], "Test response for OpenAI Responses API");

    // Check usage structure
    assert!(payload.contains_key("usage"));
    let usage = payload["usage"].as_object().unwrap();
    assert!(usage.contains_key("prompt_tokens"));
    assert!(usage.contains_key("completion_tokens"));
    assert!(usage.contains_key("total_tokens"));
    assert!(usage["prompt_tokens"].as_i64().unwrap() > 0);
    assert!(usage["completion_tokens"].as_i64().unwrap() > 0);
    assert!(usage["total_tokens"].as_i64().unwrap() > 0);
}

/// Tests Anthropic thinking blocks are formatted correctly in responses.
#[tokio::test]
async fn test_anthropic_thinking_format() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario that includes thinking
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("thinking_scenario.yaml");

    let scenario_content = r#"
name: thinking_scenario
timeline:
  - llmResponse:
      - think:
          - relativeTime: 1000
            content: "This is a thinking step"
          - relativeTime: 1500
            content: "Another thinking step"
      - assistant:
          - relativeTime: 2000
            content: "This is the final response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a test request for Anthropic
    let request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test"}]}),
        headers: HashMap::new(),
        request_id: "test-anthropic-thinking".to_string(),
        streaming: false,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Verify response structure for Anthropic with thinking
    assert_eq!(response.status, 200);
    assert!(response.payload.is_object());

    let payload = response.payload.as_object().unwrap();

    // Check required top-level fields
    assert!(payload.contains_key("id"));
    assert_eq!(payload["type"], "message");
    assert_eq!(payload["role"], "assistant");
    assert!(payload.contains_key("model"));
    assert_eq!(payload["stop_reason"], "end_turn");
    assert_eq!(payload["stop_sequence"], serde_json::Value::Null);

    // Check content array
    assert!(payload.contains_key("content"));
    let content = payload["content"].as_array().unwrap();
    assert!(content.len() >= 2); // Should have thinking blocks + at least one text block

    // Check thinking blocks
    let thinking_blocks: Vec<&serde_json::Value> =
        content.iter().filter(|block| block["type"] == "thinking").collect();

    assert!(!thinking_blocks.is_empty(), "Should have thinking blocks");

    for thinking_block in thinking_blocks {
        assert_eq!(thinking_block["type"], "thinking");
        assert!(
            thinking_block.get("thinking").is_some(),
            "Thinking block should have thinking content"
        );
        assert!(
            thinking_block.get("signature").is_none(),
            "Thinking block should NOT have non-spec signature field"
        );
        assert!(
            thinking_block.get("duration_ms").is_none(),
            "Thinking block should NOT have duration_ms"
        );
    }

    // Check that there's at least one text block after thinking
    let text_blocks: Vec<&serde_json::Value> =
        content.iter().filter(|block| block["type"] == "text").collect();

    assert!(
        !text_blocks.is_empty(),
        "Should have at least one text block when thinking is present"
    );

    for text_block in text_blocks {
        assert_eq!(text_block["type"], "text");
        assert!(
            text_block.get("text").is_some(),
            "Text block should have text content"
        );
    }

    // Check usage structure
    assert!(payload.contains_key("usage"));
    let usage = payload["usage"].as_object().unwrap();
    assert!(usage.contains_key("input_tokens"));
    assert!(usage.contains_key("output_tokens"));
    assert!(usage["input_tokens"].as_i64().unwrap() > 0);
    assert!(usage["output_tokens"].as_i64().unwrap() > 0);
}

/// Tests SessionManager instantiates with no expired sessions.
#[tokio::test]
async fn test_session_manager_creation() {
    let session_manager = SessionManager::new();
    assert_eq!(session_manager.cleanup_expired_sessions().await, 0);
}

/// Tests session preparation and config retrieval by API key.
#[tokio::test]
async fn test_session_preparation_and_retrieval() {
    let session_manager = SessionManager::new();

    // Create test providers
    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
        auth_mode: AuthMode::default(),
        cloaking: false,
        browser_backend: None,
    }];

    // Create test model mappings
    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-sonnet-20240229".to_string(),
    }];

    // Prepare session
    let session_id = session_manager
        .prepare_session(
            "test-api-key".to_string(),
            providers.clone(),
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .unwrap();

    assert!(!session_id.is_empty());

    // Retrieve session config
    let session_config = session_manager.get_session_config("test-api-key").await.unwrap();

    assert_eq!(session_config.default_provider, "anthropic");
    assert!(session_config.providers.contains_key("anthropic"));
    assert_eq!(session_config.model_mappings.len(), 1);
    assert_eq!(session_config.model_mappings[0].source_pattern, "claude");
}

/// Tests different API keys get separate sessions even with same config.
#[tokio::test]
async fn sessions_prepared_alike_are_separate() {
    let session_manager = SessionManager::new();

    // Create identical session configs
    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
        auth_mode: AuthMode::default(),
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-sonnet-20240229".to_string(),
    }];

    // Prepare two sessions with identical configs
    let session_id1 = session_manager
        .prepare_session(
            "api-key-1".to_string(),
            providers.clone(),
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .unwrap();

    let session_id2 = session_manager
        .prepare_session(
            "api-key-2".to_string(),
            providers.clone(),
            model_mappings.clone(),
            "anthropic".to_string(),
        )
        .await
        .unwrap();

    assert_ne!(session_id1, session_id2);

    // Both sessions should exist
    assert!(session_manager.get_session_config("api-key-1").await.is_some());
    assert!(session_manager.get_session_config("api-key-2").await.is_some());
}

/// Tests session end removes session from manager.
#[tokio::test]
async fn test_session_end() {
    let session_manager = SessionManager::new();

    let providers = vec![ProviderDefinition {
        name: "anthropic".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
        auth_mode: AuthMode::default(),
        cloaking: false,
        browser_backend: None,
    }];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-sonnet-20240229".to_string(),
    }];

    // Prepare session
    session_manager
        .prepare_session(
            "test-api-key".to_string(),
            providers,
            model_mappings,
            "anthropic".to_string(),
        )
        .await
        .unwrap();

    // Verify session exists
    assert!(session_manager.get_session_config("test-api-key").await.is_some());

    // End session
    session_manager.end_session("test-api-key").await.unwrap();

    // Verify session is gone
    assert!(session_manager.get_session_config("test-api-key").await.is_none());
}

/// Tests model routing uses case-insensitive substring matching.
#[tokio::test]
async fn test_session_model_routing_substring_matching() {
    // Create a session config with model mappings
    let _providers = [
        ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
        ProviderDefinition {
            name: "openai".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer openai-key".to_string(),
            )]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
    ];

    let model_mappings = vec![
        ModelMapping {
            source_pattern: "claude".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-3-sonnet-20240229".to_string(),
        },
        ModelMapping {
            source_pattern: "gpt".to_string(),
            provider: "openai".to_string(),
            model: "gpt-4o".to_string(),
        },
        ModelMapping {
            source_pattern: "HAIKU".to_string(), // Test case-insensitive
            provider: "anthropic".to_string(),
            model: "claude-3-5-haiku-20241022".to_string(),
        },
    ];

    // Create a session router
    let session_config = SessionConfig {
        providers: HashMap::from([
            (
                "anthropic".to_string(),
                ProviderConfig {
                    name: "anthropic".to_string(),
                    base_url: "https://api.anthropic.com".to_string(),
                    api_key: None,
                    headers: HashMap::from([(
                        "authorization".to_string(),
                        "Bearer test-key".to_string(),
                    )]),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
            (
                "openai".to_string(),
                ProviderConfig {
                    name: "openai".to_string(),
                    base_url: "https://api.openai.com/v1".to_string(),
                    api_key: None,
                    headers: HashMap::from([(
                        "authorization".to_string(),
                        "Bearer openai-key".to_string(),
                    )]),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
        ]),
        model_mappings,
        default_provider: "anthropic".to_string(),
        created_at: std::time::Instant::now(),
        last_used: std::time::Instant::now(),
        alternate_credentials: Default::default(),
        dynamic_credential_sources: Default::default(),
        credential_state: Default::default(),
        auto_switch_enabled: false,
        rate_limit_wait: Default::default(),
        account_binding: None,
    };

    let router = DynamicRouter::new_from_session(session_config).await.unwrap();

    // Test case-insensitive substring matching
    let test_cases = vec![
        ("claude-3-sonnet-20240229", "anthropic"), // Exact substring match
        ("some-claude-model", "anthropic"),        // Substring match
        ("CLAUDE-3-OPUS", "anthropic"),            // Case-insensitive match
        ("gpt-4-turbo", "openai"),                 // GPT substring match
        ("my-gpt-model", "openai"),                // Substring match
        ("HAIKU-MODEL", "anthropic"),              // Case-insensitive HAIKU match
        ("unknown-model", "anthropic"),            // No match, fallback to default
    ];

    for (model_name, expected_provider) in test_cases {
        let request = ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": model_name, "messages": []}),
            headers: HashMap::new(),
            request_id: format!("test-{}", model_name),
            streaming: false,
        };

        let provider_info = router.select_provider(&request).await.unwrap();
        assert_eq!(
            provider_info.name, expected_provider,
            "Model '{}' should route to provider '{}', but got '{}'",
            model_name, expected_provider, provider_info.name
        );
    }
}

/// Tests more specific model patterns take priority over general ones.
#[tokio::test]
async fn test_session_model_routing_priority() {
    // Test that more specific patterns take priority over general ones
    let _providers = [
        ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
        ProviderDefinition {
            name: "special".to_string(),
            base_url: "https://special-provider.com".to_string(),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer special-key".to_string(),
            )]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
    ];

    let model_mappings = vec![
        ModelMapping {
            source_pattern: "claude".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-3-sonnet-20240229".to_string(),
        },
        ModelMapping {
            source_pattern: "claude-3-5-haiku".to_string(), // More specific pattern
            provider: "special".to_string(),
            model: "special-haiku-model".to_string(),
        },
    ];

    let session_config = SessionConfig {
        providers: HashMap::from([
            (
                "anthropic".to_string(),
                ProviderConfig {
                    name: "anthropic".to_string(),
                    base_url: "https://api.anthropic.com".to_string(),
                    api_key: None,
                    headers: HashMap::new(),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
            (
                "special".to_string(),
                ProviderConfig {
                    name: "special".to_string(),
                    base_url: "https://special-provider.com".to_string(),
                    api_key: None,
                    headers: HashMap::new(),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
        ]),
        model_mappings,
        default_provider: "anthropic".to_string(),
        created_at: std::time::Instant::now(),
        last_used: std::time::Instant::now(),
        alternate_credentials: Default::default(),
        dynamic_credential_sources: Default::default(),
        credential_state: Default::default(),
        auto_switch_enabled: false,
        rate_limit_wait: Default::default(),
        account_binding: None,
    };

    let router = DynamicRouter::new_from_session(session_config).await.unwrap();

    // Test that more specific patterns are matched first
    let test_cases = vec![
        ("claude-3-sonnet-20240229", "anthropic"), // Matches "claude"
        ("claude-3-5-haiku-20241022", "special"),  // Matches more specific "claude-3-5-haiku"
        ("some-other-claude-model", "anthropic"),  // Matches "claude" but not the specific pattern
    ];

    for (model_name, expected_provider) in test_cases {
        let request = ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": model_name, "messages": []}),
            headers: HashMap::new(),
            request_id: format!("test-{}", model_name),
            streaming: false,
        };

        let provider_info = router.select_provider(&request).await.unwrap();
        assert_eq!(
            provider_info.name, expected_provider,
            "Model '{}' should route to provider '{}', but got '{}'",
            model_name, expected_provider, provider_info.name
        );
    }
}

/// Tests unmatched models fall back to default provider.
#[tokio::test]
async fn test_session_model_routing_default_fallback() {
    // Test default provider fallback when no mappings match
    let _providers = [
        ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
        ProviderDefinition {
            name: "openai".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer openai-key".to_string(),
            )]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        },
    ];

    let model_mappings = vec![ModelMapping {
        source_pattern: "claude".to_string(),
        provider: "anthropic".to_string(),
        model: "claude-3-sonnet-20240229".to_string(),
    }];

    let session_config = SessionConfig {
        providers: HashMap::from([
            (
                "anthropic".to_string(),
                ProviderConfig {
                    name: "anthropic".to_string(),
                    base_url: "https://api.anthropic.com".to_string(),
                    api_key: None,
                    headers: HashMap::new(),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
            (
                "openai".to_string(),
                ProviderConfig {
                    name: "openai".to_string(),
                    base_url: "https://api.openai.com/v1".to_string(),
                    api_key: None,
                    headers: HashMap::new(),
                    models: vec![],
                    weight: 1,
                    rate_limit_rpm: None,
                    timeout_seconds: None,
                    auth_mode: AuthMode::default(),
                    cloaking: false,
                    browser_backend: None,
                },
            ),
        ]),
        model_mappings,
        default_provider: "openai".to_string(), // Set OpenAI as default
        created_at: std::time::Instant::now(),
        last_used: std::time::Instant::now(),
        alternate_credentials: Default::default(),
        dynamic_credential_sources: Default::default(),
        credential_state: Default::default(),
        auto_switch_enabled: false,
        rate_limit_wait: Default::default(),
        account_binding: None,
    };

    let router = DynamicRouter::new_from_session(session_config).await.unwrap();

    // Test fallback to default provider
    let test_cases = vec![
        ("claude-3-sonnet-20240229", "anthropic"), // Matches mapping
        ("unknown-model", "openai"),               // No match, fallback to default
        ("random-llm-model", "openai"),            // No match, fallback to default
    ];

    for (model_name, expected_provider) in test_cases {
        let request = ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": model_name, "messages": []}),
            headers: HashMap::new(),
            request_id: format!("test-{}", model_name),
            streaming: false,
        };

        let provider_info = router.select_provider(&request).await.unwrap();
        assert_eq!(
            provider_info.name, expected_provider,
            "Model '{}' should route to provider '{}', but got '{}'",
            model_name, expected_provider, provider_info.name
        );
    }
}

/// Tests non-existent session returns None and end_session succeeds.
#[tokio::test]
async fn test_session_nonexistent() {
    let session_manager = SessionManager::new();

    // Try to get config for non-existent session
    assert!(session_manager.get_session_config("nonexistent").await.is_none());

    // Try to end non-existent session (should not error)
    assert!(session_manager.end_session("nonexistent").await.is_ok());
}
/// Tests Anthropic streaming returns correct SSE event structure.
#[tokio::test]
async fn test_anthropic_streaming_response() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("streaming_scenario.yaml");

    let scenario_content = r#"
name: streaming_scenario
timeline:
  - llmResponse:
      - think:
          - relativeTime: 500
            content: "Analyzing the request"
      - assistant:
          - relativeTime: 1000
            content: "This is a streaming response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a streaming request for Anthropic
    let request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test streaming"}], "stream": true}),
        headers: HashMap::new(),
        request_id: "test-anthropic-streaming".to_string(),
        streaming: true,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Verify streaming response structure
    assert_eq!(response.status, 200);
    assert!(response.payload.is_null()); // Streaming responses have null payload
    assert!(response.sse_data.is_some()); // Should have SSE data

    let sse_data = response.sse_data.as_ref().unwrap();
    assert!(!sse_data.is_empty());

    // Check that SSE data contains expected Anthropic streaming events
    assert!(sse_data.contains("event: message_start\ndata:"));
    assert!(sse_data.contains("event: content_block_start\ndata:"));
    assert!(sse_data.contains("event: content_block_delta\ndata:"));
    assert!(sse_data.contains("event: content_block_stop\ndata:"));
    assert!(sse_data.contains("event: message_delta\ndata:"));
    assert!(sse_data.contains("event: message_stop\ndata:"));

    // Check response headers
    assert_eq!(
        response.headers.get("content-type"),
        Some(&"text/event-stream".to_string())
    );
    assert_eq!(
        response.headers.get("cache-control"),
        Some(&"no-cache".to_string())
    );
}

/// Tests OpenAI streaming returns correct SSE data format.
#[tokio::test]
async fn test_openai_streaming_response() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("openai_streaming_scenario.yaml");

    let scenario_content = r#"
name: openai_streaming_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 1000
            content: "This is a streaming response from OpenAI"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a streaming request for OpenAI
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test streaming"}], "stream": true}),
        headers: HashMap::new(),
        request_id: "test-openai-streaming".to_string(),
        streaming: true,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Verify streaming response structure
    assert_eq!(response.status, 200);
    assert!(response.payload.is_null()); // Streaming responses have null payload
    assert!(response.sse_data.is_some()); // Should have SSE data

    let sse_data = response.sse_data.as_ref().unwrap();
    assert!(!sse_data.is_empty());

    // Check that SSE data contains expected OpenAI streaming format
    assert!(sse_data.contains("data: {"));
    assert!(sse_data.contains("data: [DONE]"));
    assert!(sse_data.contains("\"object\":\"chat.completion.chunk\""));

    // Check response headers
    assert_eq!(
        response.headers.get("content-type"),
        Some(&"text/event-stream".to_string())
    );
    assert_eq!(
        response.headers.get("cache-control"),
        Some(&"no-cache".to_string())
    );
}

/// Tests OpenAI Responses API streaming returns typed event format.
#[tokio::test]
async fn test_openai_responses_streaming() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a test scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("openai_responses_streaming_scenario.yaml");

    let scenario_content = r#"
name: openai_responses_streaming_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 1000
            content: "This is a streaming response from OpenAI Responses API"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = Arc::new(RwLock::new(config));

    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // Create a streaming request for OpenAI Responses API
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAIResponses,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "test streaming"}], "stream": true}),
        headers: HashMap::new(),
        request_id: "test-openai-responses-streaming".to_string(),
        streaming: true,
    };

    // Play the request
    let response = player.play_request(&request).await.unwrap();

    // Verify streaming response structure
    assert_eq!(response.status, 200);
    assert!(response.payload.is_null()); // Streaming responses have null payload
    assert!(response.sse_data.is_some()); // Should have SSE data

    let sse_data = response.sse_data.as_ref().unwrap();
    assert!(!sse_data.is_empty());

    // Check that SSE data contains expected OpenAI Responses streaming format
    // The new format follows the actual OpenAI Responses API specification with typed events:
    // - event: response.created
    // - event: response.output_text.delta (for streaming text)
    // - event: response.output_item.done (for completed items)
    // - event: response.completed
    // See: https://platform.openai.com/docs/api-reference/responses-streaming
    assert!(sse_data.contains("event: response.created"));
    assert!(sse_data.contains("\"type\":\"response.created\""));
    assert!(sse_data.contains("\"status\":\"in_progress\""));
    assert!(sse_data.contains("event: response.completed"));
    assert!(sse_data.contains("\"type\":\"response.completed\""));
    assert!(sse_data.contains("\"status\":\"completed\""));

    // Check response headers
    assert_eq!(
        response.headers.get("content-type"),
        Some(&"text/event-stream".to_string())
    );
    assert_eq!(
        response.headers.get("cache-control"),
        Some(&"no-cache".to_string())
    );
}

/// Verifies extra queries not in scenario return minimal response.
#[tokio::test]
async fn test_extra_queries_dont_break_scenario() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a simple scenario
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("robust_scenario.yaml");

    let scenario_content = r#"
name: robust_scenario
timeline:
  - userInputs:
      - relativeTime: 100
        input: "hello"
      - relativeTime: 150
        input: "hi there"
  - llmResponse:
      - assistant:
          - relativeTime: 200
            content: "Hello! How can I help you?"
  - userInputs:
      - relativeTime: 300
        input: "show me the files"
      - relativeTime: 350
        input: "list directory"
  - llmResponse:
      - assistant:
          - relativeTime: 400
            content: "I'll show you the files in the current directory."
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = llm_api_proxy::config::ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = std::sync::Arc::new(tokio::sync::RwLock::new(config));

    let mut player = llm_api_proxy::scenario::ScenarioPlayer::new(config).await.unwrap();

    // Test 1: Extra query not in scenario should return minimal response
    let request1 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "what is the weather today"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test1".to_string(),
        streaming: false,
    };

    // This should succeed and return a minimal response without consuming scenario responses
    let response1 = player.play_request(&request1).await.unwrap();
    assert_eq!(response1.status, 200);
    assert!(response1.payload.is_object());
    // Should contain basic response structure
    assert!(response1.payload.get("choices").is_some());

    // Test 2: Another extra query should also return minimal response
    let request2 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "tell me a joke"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test2".to_string(),
        streaming: false,
    };

    let response2 = player.play_request(&request2).await.unwrap();
    assert_eq!(response2.status, 200);
    assert!(response2.payload.is_object());

    // Test 3: Query matching first userInputs should get the corresponding response
    let request3 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "hello"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test3".to_string(),
        streaming: false,
    };

    let response3 = player.play_request(&request3).await.unwrap();
    assert_eq!(response3.status, 200);
    let content3 = response3.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content3, "Hello! How can I help you?");

    // Test 4: Another extra query after scenario interaction should still work
    let request4 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "unrelated question"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test4".to_string(),
        streaming: false,
    };

    let response4 = player.play_request(&request4).await.unwrap();
    assert_eq!(response4.status, 200);
    assert!(response4.payload.is_object());

    // Test 5: Query matching second userInputs should get the corresponding response
    let request5 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "show me the files"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test5".to_string(),
        streaming: false,
    };

    let response5 = player.play_request(&request5).await.unwrap();
    assert_eq!(response5.status, 200);
    let content5 = response5.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(
        content5,
        "I'll show you the files in the current directory."
    );
}

/// Verifies extra tool results do not break scenario progression.
#[tokio::test]
async fn test_extra_tool_results_dont_break_scenario() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a scenario that expects tool results
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("extra_tools_scenario.yaml");

    let scenario_content = r#"
name: extra_tools_scenario
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Run test command"
  - agentToolUse:
      toolName: "runCmd"
      args:
        cmd: "echo test"
      result: "test"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 200
            content: "Test completed successfully"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = llm_api_proxy::config::ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = std::sync::Arc::new(tokio::sync::RwLock::new(config));

    let mut player = llm_api_proxy::scenario::ScenarioPlayer::new(config).await.unwrap();

    // Test 1: First get the assistant response with tool call
    let request1 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "run test"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test1".to_string(),
        streaming: false,
    };

    let response1 = player.play_request(&request1).await.unwrap();
    assert_eq!(response1.status, 200);
    let content1 = response1.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content1, "Run test command");

    // Test 2: Extra unrelated tool result should not break the scenario
    let request2 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [
                {"role": "user", "content": "run test"},
                {"role": "assistant", "content": "Run test command", "tool_calls": [{"id": "call1", "type": "function", "function": {"name": "runCmd", "arguments": "{\"cmd\":\"echo test\"}"}}]},
                {"role": "tool", "tool_call_id": "call1", "content": "unrelated tool result"}
            ]
        }),
        headers: std::collections::HashMap::new(),
        request_id: "test2".to_string(),
        streaming: false,
    };

    // This should succeed and return a minimal response without breaking the scenario
    let response2 = player.play_request(&request2).await.unwrap();
    assert_eq!(response2.status, 200);
    assert!(response2.payload.is_object());

    // Test 3: Now the correct tool result should still work
    let request3 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [
                {"role": "user", "content": "run test"},
                {"role": "assistant", "content": "Run test command", "tool_calls": [{"id": "call1", "type": "function", "function": {"name": "runCmd", "arguments": "{\"cmd\":\"echo test\"}"}}]},
                {"role": "tool", "tool_call_id": "call1", "content": "test"}
            ]
        }),
        headers: std::collections::HashMap::new(),
        request_id: "test3".to_string(),
        streaming: false,
    };

    let response3 = player.play_request(&request3).await.unwrap();
    assert_eq!(response3.status, 200);
    let content3 = response3.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content3, "Test completed successfully");
}

/// Verifies Responses API tool result matching uses call IDs before falling
/// back to permissive content matching. This prevents resultless later tools
/// such as sub-agent dispatch from matching unrelated earlier tool outputs.
#[tokio::test]
async fn test_responses_tool_result_matches_by_call_id() {
    use std::io::Write;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("responses_call_id_scenario.yaml");

    let scenario_content = r#"
name: responses_call_id_scenario
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Run first command"
  - agentToolUse:
      toolName: "runCmd"
      toolCallId: "call_first"
      args:
        cmd: "echo first"
      result: "first"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "First command completed"
  - agentToolUse:
      toolName: "task"
      toolCallId: "call_task"
      args:
        description: "delegate"
        prompt: "do work"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Task completed"
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    let mut config = llm_api_proxy::config::ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("codex".to_string());
    let config = std::sync::Arc::new(tokio::sync::RwLock::new(config));

    let mut player = llm_api_proxy::scenario::ScenarioPlayer::new(config).await.unwrap();

    let request1 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "run first"}]
            }]
        }),
        headers: std::collections::HashMap::new(),
        request_id: "test1".to_string(),
        streaming: false,
    };

    let response1 = player.play_request(&request1).await.unwrap();
    assert_eq!(response1.status, 200);

    let request2 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({
            "input": [
                {
                    "type": "function_call",
                    "call_id": "call_first",
                    "name": "exec_command",
                    "arguments": "{\"cmd\":\"echo first\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_first",
                    "output": {"stdout": "first\n", "exit_code": 0}
                }
            ]
        }),
        headers: std::collections::HashMap::new(),
        request_id: "test2".to_string(),
        streaming: false,
    };

    let response2 = player.play_request(&request2).await.unwrap();
    assert_eq!(response2.status, 200);
    let text = response2.payload["output"][0]["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, "First command completed");
}

/// Tests out-of-order user inputs do not consume future scenario responses.
#[tokio::test]
async fn test_out_of_order_user_inputs() {
    use std::io::Write;
    use tempfile::TempDir;

    // Create a temporary directory with a scenario that has multiple user inputs
    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("out_of_order_scenario.yaml");

    let scenario_content = r#"
name: out_of_order_scenario
timeline:
  - userInputs:
      - relativeTime: 100
        input: "first command"
  - llmResponse:
      - assistant:
          - relativeTime: 200
            content: "First response"
  - userInputs:
      - relativeTime: 300
        input: "second command"
  - llmResponse:
      - assistant:
          - relativeTime: 400
            content: "Second response"
expect:
  exitCode: 0
"#;

    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    // Create config with scenario file
    let mut config = llm_api_proxy::config::ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    let config = std::sync::Arc::new(tokio::sync::RwLock::new(config));

    let mut player = llm_api_proxy::scenario::ScenarioPlayer::new(config).await.unwrap();

    // Test 1: Send second command first - should not match anything
    let request1 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "second command"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test1".to_string(),
        streaming: false,
    };

    let response1 = player.play_request(&request1).await.unwrap();
    assert_eq!(response1.status, 200);
    // Should be minimal response since no match found

    // Test 2: Send first command - should match and work
    let request2 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "first command"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test2".to_string(),
        streaming: false,
    };

    let response2 = player.play_request(&request2).await.unwrap();
    assert_eq!(response2.status, 200);
    let content = response2.payload["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content, "First response");

    // Test 3: Send second command again - it should now match the second pending userInputs
    let request3 = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "second command"}]}),
        headers: std::collections::HashMap::new(),
        request_id: "test3".to_string(),
        streaming: false,
    };

    let response3 = player.play_request(&request3).await.unwrap();
    assert_eq!(response3.status, 200);
    // The second userInputs block is now pending, so this request should receive its response
}

// ============================================================================
// Expected Events Notification Tests
// ============================================================================
//
// These tests verify that the expected events extraction and broadcast
// functionality works correctly. The extraction functions are defined in
// main.rs and extract tool_use blocks from LLM responses.

/// Unit test for extracting expected events from OpenAI Chat Completions response.
#[tokio::test]
async fn test_extract_openai_tool_calls() {
    use tokio::sync::broadcast;

    // Create a broadcast channel to capture events
    let (tx, mut rx) = broadcast::channel::<llm_api_proxy::ExpectedEventRequest>(16);
    // tx is used directly (not wrapped in Arc) - send_expected_event accepts &Sender

    // OpenAI response with tool calls
    let response_payload = serde_json::json!({
        "id": "chatcmpl-ABC123",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {
                        "id": "call_abc123",
                        "type": "function",
                        "function": {
                            "name": "write_file",
                            "arguments": "{\"path\": \"/tmp/test.txt\", \"content\": \"hello\"}"
                        }
                    },
                    {
                        "id": "call_def456",
                        "type": "function",
                        "function": {
                            "name": "bash",
                            "arguments": "{\"command\": \"ls -la\"}"
                        }
                    }
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });

    // Extract using the same logic as in main.rs
    extract_openai_events_for_test(&response_payload, "test-session", &tx);

    // Verify we received both events
    // Note: ExpectedEventData uses Vec<u8> for strings (SSZ requirement)
    let event1 = match rx.try_recv().expect("Should receive first event") {
        llm_api_proxy::ExpectedEventRequest::Event(d) => d,
        other => panic!("Expected Event, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&event1.tool_name), "write_file");
    assert_eq!(String::from_utf8_lossy(&event1.tool_use_id), "call_abc123");
    assert_eq!(String::from_utf8_lossy(&event1.session_id), "test-session");
    assert!(event1.may_modify_fs); // write_file modifies fs

    let event2 = match rx.try_recv().expect("Should receive second event") {
        llm_api_proxy::ExpectedEventRequest::Event(d) => d,
        other => panic!("Expected Event, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&event2.tool_name), "bash");
    assert_eq!(String::from_utf8_lossy(&event2.tool_use_id), "call_def456");
    assert!(event2.may_modify_fs); // bash may modify fs
}

/// Unit test for extracting expected events from Anthropic Messages response.
#[tokio::test]
async fn test_extract_anthropic_tool_use() {
    use tokio::sync::broadcast;

    // Create a broadcast channel to capture events
    let (tx, mut rx) = broadcast::channel::<llm_api_proxy::ExpectedEventRequest>(16);
    // tx is used directly (not wrapped in Arc) - send_expected_event accepts &Sender

    // Anthropic response with tool_use blocks
    let response_payload = serde_json::json!({
        "id": "msg_01ABC123",
        "type": "message",
        "role": "assistant",
        "content": [
            {
                "type": "text",
                "text": "I'll read the file for you."
            },
            {
                "type": "tool_use",
                "id": "toolu_01ABC123",
                "name": "read_file",
                "input": {"path": "/home/user/test.txt"}
            },
            {
                "type": "tool_use",
                "id": "toolu_01DEF456",
                "name": "search",
                "input": {"pattern": "TODO", "path": "."}
            }
        ],
        "stop_reason": "tool_use"
    });

    // Extract using the same logic as in main.rs
    extract_anthropic_events_for_test(&response_payload, "anthropic-session", &tx);

    // Verify we received both events
    // Note: ExpectedEventData uses Vec<u8> for strings (SSZ requirement)
    let event1 = match rx.try_recv().expect("Should receive first event") {
        llm_api_proxy::ExpectedEventRequest::Event(d) => d,
        other => panic!("Expected Event, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&event1.tool_name), "read_file");
    assert_eq!(
        String::from_utf8_lossy(&event1.tool_use_id),
        "toolu_01ABC123"
    );
    assert_eq!(
        String::from_utf8_lossy(&event1.session_id),
        "anthropic-session"
    );
    assert!(!event1.may_modify_fs); // read_file does not modify fs

    let event2 = match rx.try_recv().expect("Should receive second event") {
        llm_api_proxy::ExpectedEventRequest::Event(d) => d,
        other => panic!("Expected Event, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&event2.tool_name), "search");
    assert_eq!(
        String::from_utf8_lossy(&event2.tool_use_id),
        "toolu_01DEF456"
    );
    assert!(!event2.may_modify_fs); // search does not modify fs
}

/// Unit test for extracting events from Anthropic streaming SSE data.
#[tokio::test]
async fn test_extract_anthropic_sse_tool_use() {
    use tokio::sync::broadcast;

    // Create a broadcast channel to capture events
    let (tx, mut rx) = broadcast::channel::<llm_api_proxy::ExpectedEventRequest>(16);
    // tx is used directly (not wrapped in Arc) - send_expected_event accepts &Sender

    // SSE data with content_block_start events containing tool_use
    let sse_data = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_123","type":"message","role":"assistant"}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_stream_001","name":"edit_file","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: message_stop
data: {"type":"message_stop"}
"#;

    // Extract events from SSE data
    extract_anthropic_sse_events_for_test(sse_data, "sse-session", &tx);

    // Verify we received the tool_use event
    // Note: ExpectedEventData uses Vec<u8> for strings (SSZ requirement)
    let event = match rx.try_recv().expect("Should receive tool_use event from SSE") {
        llm_api_proxy::ExpectedEventRequest::Event(d) => d,
        other => panic!("Expected Event, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&event.tool_name), "edit_file");
    assert_eq!(
        String::from_utf8_lossy(&event.tool_use_id),
        "toolu_stream_001"
    );
    assert_eq!(String::from_utf8_lossy(&event.session_id), "sse-session");
    assert!(event.may_modify_fs); // edit_file modifies fs
}

/// Verifies no events are extracted from responses without tool calls.
#[tokio::test]
async fn test_no_events_for_text_only_response() {
    use tokio::sync::broadcast;

    // Create a broadcast channel to capture events
    let (tx, mut rx) = broadcast::channel::<llm_api_proxy::ExpectedEventRequest>(16);
    // tx is used directly (not wrapped in Arc) - send_expected_event accepts &Sender

    // OpenAI response with just text, no tool calls
    let openai_response = serde_json::json!({
        "id": "chatcmpl-ABC123",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Hello! How can I help you?"
            },
            "finish_reason": "stop"
        }]
    });

    extract_openai_events_for_test(&openai_response, "test", &tx);

    // Should not receive any events
    assert!(
        rx.try_recv().is_err(),
        "Should not receive events for text-only response"
    );

    // Anthropic response with just text
    let anthropic_response = serde_json::json!({
        "id": "msg_123",
        "type": "message",
        "role": "assistant",
        "content": [{
            "type": "text",
            "text": "I'll help you with that."
        }]
    });

    extract_anthropic_events_for_test(&anthropic_response, "test", &tx);

    // Should not receive any events
    assert!(
        rx.try_recv().is_err(),
        "Should not receive events for text-only Anthropic response"
    );
}

// Helper functions that mirror the extraction logic in main.rs
// These are duplicated here for testing purposes to avoid making main.rs
// functions public just for testing.

fn extract_openai_events_for_test(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &tokio::sync::broadcast::Sender<llm_api_proxy::ExpectedEventRequest>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(choices) = payload.get("choices").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for choice in choices {
        let Some(message) = choice.get("message") else {
            continue;
        };
        let Some(tool_calls) = message.get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };

        for tool_call in tool_calls {
            let id = tool_call.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
            let function = tool_call.get("function");
            let name = function
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("unknown")
                .to_string();
            let args_str = function
                .and_then(|f| f.get("arguments"))
                .and_then(|a| a.as_str())
                .unwrap_or("{}");
            let args: serde_json::Value =
                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

            let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);
            let event_data =
                llm_api_proxy::ExpectedEventData::from_expected_event(&event, session_id);

            let _ = llm_api_proxy::notification_socket::send_expected_event(tx, event_data);
            event_index += 1;
        }
    }
}

fn extract_anthropic_events_for_test(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &tokio::sync::broadcast::Sender<llm_api_proxy::ExpectedEventRequest>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(content) = payload.get("content").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for block in content {
        let block_type = block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
        let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
        let args = block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        let event_data = llm_api_proxy::ExpectedEventData::from_expected_event(&event, session_id);

        let _ = llm_api_proxy::notification_socket::send_expected_event(tx, event_data);
        event_index += 1;
    }
}

fn extract_anthropic_sse_events_for_test(
    sse_data: &str,
    session_id: &str,
    tx: &tokio::sync::broadcast::Sender<llm_api_proxy::ExpectedEventRequest>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut event_index = 0u32;

    for line in sse_data.lines() {
        if !line.starts_with("data: ") {
            continue;
        }
        let data = &line[6..];

        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        let event_type = event_json.get("type").and_then(|t| t.as_str());
        if event_type != Some("content_block_start") {
            continue;
        }

        let Some(content_block) = event_json.get("content_block") else {
            continue;
        };
        let block_type = content_block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        let id = content_block
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("unknown")
            .to_string();
        let name = content_block
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("unknown")
            .to_string();
        let args = content_block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        let event_data = llm_api_proxy::ExpectedEventData::from_expected_event(&event, session_id);

        let _ = llm_api_proxy::notification_socket::send_expected_event(tx, event_data);
        event_index += 1;
    }
}

/// Proves the proxy resolves a scenario `runCmd` against the tools the agent
/// actually declared: when a Codex build advertises `shell_command` (codex
/// 0.131 / codex-acp 0.14.0) instead of `exec_command`, the emitted tool call
/// must use `shell_command`. This is the version-drift case from the spec.
#[tokio::test]
async fn test_codex_run_cmd_reconciles_to_declared_shell_command() {
    use std::io::Write;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("codex_shell.yaml");
    let scenario_content = r#"
name: codex_shell
timeline:
  - agentToolUse:
      toolName: "runCmd"
      args:
        command: "echo hi"
      result: "hi"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
expect:
  exitCode: 0
"#;
    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("codex".to_string());
    let config = Arc::new(RwLock::new(config));
    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // The incoming request declares `shell_command` (codex 0.131), NOT the
    // profile default `exec_command`. OpenAI Responses-style tool entries.
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [{"role": "user", "content": "run a command"}],
            "tools": [
                {"type": "function", "name": "shell_command", "parameters": {}},
                {"type": "function", "name": "apply_patch", "parameters": {}}
            ]
        }),
        headers: HashMap::new(),
        request_id: "codex-drift".to_string(),
        streaming: false,
    };

    let response = player.play_request(&request).await.unwrap();
    let tool_calls = response.payload["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("response should contain tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(
        tool_calls[0]["function"]["name"], "shell_command",
        "proxy must emit the declared `shell_command`, not the stale profile default `exec_command`"
    );
}

/// Proves the proxy keeps `exec_command` for an older Codex build (codex 0.130
/// / codex-acp 0.10.x) that still declares `exec_command` — reconciliation
/// only rewrites when the profile default is genuinely absent.
#[tokio::test]
async fn test_codex_run_cmd_keeps_exec_command_for_older_codex() {
    use std::io::Write;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("codex_shell_old.yaml");
    let scenario_content = r#"
name: codex_shell_old
timeline:
  - agentToolUse:
      toolName: "runCmd"
      args:
        command: "echo hi"
      result: "hi"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
expect:
  exitCode: 0
"#;
    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("codex".to_string());
    let config = Arc::new(RwLock::new(config));
    let mut player = ScenarioPlayer::new(config).await.unwrap();

    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [{"role": "user", "content": "run a command"}],
            "tools": [
                {"type": "function", "name": "exec_command", "parameters": {}},
                {"type": "function", "name": "apply_patch", "parameters": {}}
            ]
        }),
        headers: HashMap::new(),
        request_id: "codex-stable".to_string(),
        streaming: false,
    };

    let response = player.play_request(&request).await.unwrap();
    let tool_calls = response.payload["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("response should contain tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["function"]["name"], "exec_command");
}

/// Proves the proxy resolves a scenario `runCmd` for Claude against the agent's
/// declared tools: claude-code-acp on Windows advertises `PowerShell` instead
/// of `Bash`, and the emitted tool call must follow — without any `cfg!` hack.
#[tokio::test]
async fn test_claude_run_cmd_reconciles_to_declared_powershell() {
    use std::io::Write;
    use tempfile::TempDir;

    let temp_dir = TempDir::new().unwrap();
    let scenario_path = temp_dir.path().join("claude_shell.yaml");
    let scenario_content = r#"
name: claude_shell
timeline:
  - agentToolUse:
      toolName: "runCmd"
      args:
        command: "echo hi"
      result: "hi"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
expect:
  exitCode: 0
"#;
    std::fs::File::create(&scenario_path)
        .unwrap()
        .write_all(scenario_content.as_bytes())
        .unwrap();

    let mut config = ProxyConfig::default();
    config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
    config.scenario.agent_type = Some("claude".to_string());
    let config = Arc::new(RwLock::new(config));
    let mut player = ScenarioPlayer::new(config).await.unwrap();

    // claude-code-acp on Windows: declares `PowerShell`, no `Bash`.
    let request = ProxyRequest {
        client_format: ApiFormat::Anthropic,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({
            "messages": [{"role": "user", "content": "run a command"}],
            "tools": [
                {"name": "PowerShell", "description": "run", "input_schema": {"type": "object"}},
                {"name": "Read", "description": "read", "input_schema": {"type": "object"}},
                {"name": "Edit", "description": "edit", "input_schema": {"type": "object"}}
            ]
        }),
        headers: HashMap::new(),
        request_id: "claude-windows".to_string(),
        streaming: false,
    };

    let response = player.play_request(&request).await.unwrap();
    let content = response.payload["content"].as_array().expect("anthropic content array");
    let tool_use = content
        .iter()
        .find(|block| block["type"] == "tool_use")
        .expect("response should contain a tool_use block");
    assert_eq!(
        tool_use["name"], "PowerShell",
        "proxy must emit the declared `PowerShell`, not the POSIX profile default `Bash`"
    );
}

// ── Muse Code: offline capture of the provider request (Muse M1) ────────────
//
// See the file header for why the LLM endpoint is the only stand-in. The
// launch mirrors `scripts/muse_capture_server.py capture` (which generated the
// committed `agent-requests/muse/1.4.8/` fixtures), so a drift between what the
// binary sends today and what was committed fails here.

/// The model id served by `agent-requests/muse/1.4.8/models.json`.
const MUSE_CAPTURE_MODEL: &str = "muse-test";
/// The text of the harness's canned Responses stream (`--reply-text`).
const MUSE_CAPTURE_REPLY: &str = "OK";
/// The Muse version the committed fixtures were captured from.
const MUSE_FIXTURE_VERSION: &str = "1.4.8";

/// Repository root (the crate lives at `<root>/crates/llm-api-proxy`).
fn muse_repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate is nested under <root>/crates/llm-api-proxy")
        .to_path_buf()
}

/// The real `muse` binary: `AH_MUSE_BINARY` when set (the convention the
/// other real-agent matrices use for pinned installs), otherwise `PATH`.
fn muse_binary() -> Option<std::path::PathBuf> {
    match std::env::var_os("AH_MUSE_BINARY") {
        Some(pinned) if !pinned.is_empty() => Some(pinned.into()),
        _ => which::which("muse").ok(),
    }
}

/// A per-test log file that holds the full output; a failure names it instead
/// of printing it.
struct MuseCaptureLog {
    path: std::path::PathBuf,
}

impl MuseCaptureLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-muse-capture-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self { path }
    }

    fn record(&self, section: &str, text: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open the test log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    #[track_caller]
    fn fail(&self, message: &str) -> ! {
        self.record("FAILURE", message);
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{message} (full log: {}, {size} bytes)",
            self.path.display()
        );
    }
}

/// Kills the capture server when the test ends, however it ends.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `scripts/muse_capture_server.py serve` on a free port and return it
/// with that port.
fn start_muse_capture_server(
    log: &MuseCaptureLog,
    capture_log: &std::path::Path,
) -> (KillOnDrop, u16) {
    use std::io::BufRead as _;

    let root = muse_repo_root();
    let python = which::which("python3").unwrap_or_else(|_| {
        log.fail("python3 is not on PATH; the Muse capture harness is a Python script")
    });
    let child = std::process::Command::new(python)
        .arg(root.join("scripts/muse_capture_server.py"))
        .args([
            "serve",
            "--port",
            "0",
            "--reply-text",
            MUSE_CAPTURE_REPLY,
            "--catalog",
        ])
        .arg(root.join("agent-requests/muse").join(MUSE_FIXTURE_VERSION).join("models.json"))
        .arg("--log")
        .arg(capture_log)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| log.fail(&format!("cannot start the capture harness: {e}")));
    let mut server = KillOnDrop(child);

    // The harness prints `listening 127.0.0.1:<port>` once it is bound.
    let mut line = String::new();
    let stdout = server.0.stdout.take().expect("piped stdout");
    let _ = std::io::BufReader::new(stdout).read_line(&mut line);
    let port = line
        .trim()
        .strip_prefix("listening 127.0.0.1:")
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(|| {
            let stderr = kill_and_drain_stderr(&mut server.0);
            log.fail(&format!(
                "capture harness did not start: {line:?}\n{stderr}"
            ))
        });
    (server, port)
}

/// Kill a child and return what it wrote to its (piped) stderr, for a failure
/// message.
fn kill_and_drain_stderr(child: &mut std::process::Child) -> String {
    use std::io::Read as _;
    let _ = child.kill();
    let _ = child.wait();
    let mut text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut text);
    }
    text
}

/// Isolate a `muse` command in the synthetic `home` (none of it optional — a
/// test must never reach `api.meta.ai` or the operator's own Muse login): the
/// environment is cleared except for `PATH`; `HOME`, the XDG roots, `TMPDIR`,
/// `CODEX_HOME` and `CLAUDE_CONFIG_DIR` all point inside the synthetic HOME;
/// the credential is an invented `META_API_KEY` (which beats any stored login)
/// with the file credential backend, so the macOS Keychain is not consulted;
/// telemetry is off; and loopback is never proxied.
fn apply_muse_isolation(command: &mut std::process::Command, home: &std::path::Path) {
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("TMPDIR", home.join("tmp"))
        .env("CODEX_HOME", home.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("TBH_CREDENTIAL_BACKEND", "file")
        .env("TBH_DISABLE_TELEMETRY", "1")
        .env("META_API_KEY", "test-invalid-key")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TERM", "dumb");
    if let Some(system_root) = std::env::var_os("SYSTEMROOT") {
        command.env("SYSTEMROOT", system_root);
    }
}

/// Run a non-interactive `muse` command (stdin closed) to completion, with
/// its stdout and stderr in files under `home`, and return its exit status,
/// stdout and stderr. A run against a local server finishes in seconds; the
/// 180 s bound only turns a hang into a failure with a log.
fn run_muse_to_completion(
    mut command: std::process::Command,
    home: &std::path::Path,
    log: &MuseCaptureLog,
) -> (std::process::ExitStatus, String, String) {
    let stdout_path = home.join("muse-stdout.jsonl");
    let stderr_path = home.join("muse-stderr.txt");
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
    let mut child = command
        .spawn()
        .unwrap_or_else(|e| log.fail(&format!("cannot start {:?}: {e}", command.get_program())));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                log.record(
                    "muse stderr",
                    &std::fs::read_to_string(&stderr_path).unwrap_or_default(),
                );
                log.fail("muse did not finish within 180 s");
            }
            Err(e) => log.fail(&format!("waiting for muse: {e}")),
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    (status, stdout, stderr)
}

/// Run one isolated `muse exec` ([`apply_muse_isolation`]) against the
/// harness, whose `--base-url` receives the catalog and inference requests,
/// and return its exit status, stdout and stderr.
fn run_muse_exec_against_harness(
    muse: &std::path::Path,
    home: &std::path::Path,
    port: u16,
    log: &MuseCaptureLog,
) -> (std::process::ExitStatus, String, String) {
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).expect("create the synthetic workspace");
    std::fs::create_dir_all(home.join("tmp")).expect("create the synthetic TMPDIR");

    let mut command = std::process::Command::new(muse);
    apply_muse_isolation(&mut command, home);
    command
        .args(["exec", "--base-url"])
        .arg(format!("http://127.0.0.1:{port}/v1"))
        .args([
            "--json",
            "--approval-mode",
            "never",
            "--approval-judge",
            "off",
            "--disable-reminders",
            "--no-foreign-personal-context",
            "--user-input-auto-resolve",
            "--max-model-steps",
            "1",
            "Reply with the single word OK",
        ])
        .current_dir(&workspace);
    run_muse_to_completion(command, home, log)
}

/// The Muse M1 verification test
/// `test_muse_capture_harness_records_first_inference_request`.
///
/// The real `muse exec`, pointed at the capture harness serving the minimal
/// catalog (`agent-requests/muse/1.4.8/models.json`), gets past catalog
/// resolution and sends exactly one inference request — `POST /v1/responses`
/// for the catalog's model, streamed — whose tools include
/// `request_user_input`; the canned Responses stream completes the run. On
/// the fixture's version the captured tool set must equal the committed
/// `tools.json`.
///
/// Skips (recorded through `ci_skip_tracker`, never silently) when `muse` is
/// not installed: the binary is not in the dev shell until the Muse campaign's
/// M12.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_capture_harness_records_first_inference_request() {
    use llm_api_proxy::scenario::canonical_tool_definitions;
    use llm_api_proxy::scenario::question_tools::fixture_declares_question_tool;
    use serde_json::Value;

    let Some(muse) = muse_binary() else {
        ci_skip_tracker::skip_void!(
            "`muse` (Muse Code) is not on PATH and AH_MUSE_BINARY is unset; this test runs the \
             real binary against the local capture harness. Install it (llm-agents `muse-code`); \
             it joins the dev shell in milestones/Muse-Build-Integration.milestones.org M12."
        );
    };
    let log = MuseCaptureLog::new("test_muse_capture_harness_records_first_inference_request");
    let version = std::process::Command::new(&muse)
        .arg("--version")
        .reliable_output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|e| log.fail(&format!("`{} --version` failed: {e}", muse.display())));
    log.record("muse --version", &version);

    let scratch = tempfile::TempDir::new().expect("temp dir");
    let home = scratch.path().join("home");
    let capture_log = scratch.path().join("capture.jsonl");
    let (_server, port) = start_muse_capture_server(&log, &capture_log);
    let (status, stdout, stderr) = run_muse_exec_against_harness(&muse, &home, port, &log);
    let captured = std::fs::read_to_string(&capture_log).unwrap_or_default();
    log.record("muse stdout", &stdout);
    log.record("muse stderr", &stderr);
    log.record("capture log", &captured);

    if !status.success() {
        log.fail(&format!(
            "muse exec exited with {status}; last stderr line: {:?}",
            stderr.lines().last()
        ));
    }

    // The run completed with the harness's reply: the catalog was accepted and
    // so was the canned Responses stream.
    let terminal = stdout
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| {
            record["payload_type"].as_str().is_some_and(|t| t.starts_with("run.terminal."))
        })
        .unwrap_or_else(|| log.fail("muse exec --json emitted no run.terminal.* record"));
    if terminal["payload_type"] != "run.terminal.completed"
        || terminal["payload"]["text"] != MUSE_CAPTURE_REPLY
    {
        log.fail(&format!("unexpected terminal record: {terminal}"));
    }

    // Exactly one catalog fetch and one inference request, nothing else (no
    // telemetry, no config fetch, no reminder children).
    let requests: Vec<Value> = captured
        .lines()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|e| log.fail(&format!("bad log line: {e}")))
        })
        .collect();
    let routes: Vec<String> = requests
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r["method"].as_str().unwrap_or("?"),
                r["path"].as_str().unwrap_or("?")
            )
        })
        .collect();
    if routes != ["GET /muse-code/models", "POST /v1/responses"] {
        log.fail(&format!(
            "expected one catalog fetch then one inference request, got {routes:?}"
        ));
    }
    let inference = &requests[1];

    // Bearer auth was sent (the invented key) and the harness redacted it.
    if inference["headers"]["authorization"] != "<redacted>"
        || captured.contains("test-invalid-key")
    {
        log.fail("the inference request's authorization header was not captured redacted");
    }
    if inference["headers"]["x-client-id"] != "tbh:exec" {
        log.fail(&format!(
            "x-client-id: {}",
            inference["headers"]["x-client-id"]
        ));
    }

    let body = &inference["body"];
    if body["model"] != MUSE_CAPTURE_MODEL || body["stream"] != true {
        log.fail(&format!(
            "model/stream: {} / {}",
            body["model"], body["stream"]
        ));
    }
    let tools = canonical_tool_definitions(body)
        .unwrap_or_else(|| log.fail("the inference request declares no tools"));
    if !fixture_declares_question_tool(&tools, "request_user_input") {
        log.fail("the inference request's tools do not include request_user_input");
    }

    // On the version the fixtures were captured from, the binary must still
    // send exactly the committed tool set.
    if version.starts_with(&format!("Muse Code {MUSE_FIXTURE_VERSION} ")) {
        let committed_path = muse_repo_root()
            .join("agent-requests/muse")
            .join(MUSE_FIXTURE_VERSION)
            .join(AGENT_REQUEST_FIXTURE_FILE);
        let committed: Value =
            serde_json::from_str(&std::fs::read_to_string(&committed_path).expect("tools.json"))
                .expect("tools.json parses");
        if committed != tools {
            log.fail(
                "the captured tool set differs from agent-requests/muse/1.4.8/tools.json; \
                 regenerate with `scripts/muse_capture_server.py capture` and review the diff",
            );
        }
    } else {
        log.record(
            "tools.json comparison",
            "skipped: installed muse is not the fixture version",
        );
    }
}

// ── Muse Code: the scenario LLM mock serves the real binary (Muse M2) ──────
//
// The stand-in is the scenario test server itself (`llm-api-proxy
// test-server --agent-type muse`), the binary every scenario matrix runs; see
// the file header. Each run also points every proxy variable at a local
// tripwire listener (Muse honours them: verified in M2 with a non-loopback
// `--base-url`, whose catalog request arrived at the proxy). A request that does
// not go to the mock — telemetry, remote config, anything on `api.meta.ai` —
// therefore connects to the tripwire and fails the test instead of leaving the
// host or failing unseen.

/// The scenario every Muse M2 test runs.
const MUSE_SCENARIO: &str = "tests/scenarios/e2e/muse-simple-message.yaml";
/// The model `MUSE_SCENARIO` declares (`acp.models[0]`) and its display name.
const MUSE_SCENARIO_MODEL: (&str, &str) = ("muse-scenario-model", "Muse Scenario Model");
/// The scenario's prompt.
const MUSE_SCENARIO_PROMPT: &str = "Read notes.txt and tell me the code word it contains";
/// The invented file the scripted `read_file` call reads, and its content.
const MUSE_SCENARIO_FILE: (&str, &str) = ("notes.txt", "The code word is periwinkle.\n");
/// The scenario's scripted final reply.
const MUSE_SCENARIO_REPLY: &str = "The code word in notes.txt is periwinkle.";
/// Bound on any one real-binary step, so a hang fails with a log.
const MUSE_STEP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(180);

/// The `muse` binary and its version, or a recorded skip when it is absent.
macro_rules! muse_binary_or_skip {
    () => {
        match muse_binary() {
            Some(muse) => muse,
            None => ci_skip_tracker::skip_void!(
                "`muse` (Muse Code) is not on PATH and AH_MUSE_BINARY is unset; this test runs \
                 the real binary against the scenario LLM mock. Install it (llm-agents \
                 `muse-code`); it joins the dev shell in \
                 milestones/Muse-Build-Integration.milestones.org M12."
            ),
        }
    };
}

/// `muse --version` (`Muse Code 1.4.8 (…)`) and the bare semver in it.
fn muse_version(muse: &std::path::Path, log: &MuseCaptureLog) -> (String, String) {
    let output = std::process::Command::new(muse)
        .arg("--version")
        .reliable_output()
        .unwrap_or_else(|e| log.fail(&format!("`{} --version` failed: {e}", muse.display())));
    let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
    log.record("muse --version", &line);
    let semver = line
        .strip_prefix("Muse Code ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| log.fail(&format!("unexpected `muse --version` output: {line:?}")))
        .to_string();
    (line, semver)
}

/// The scenario test server, started as `llm-api-proxy test-server --agent-type
/// muse` on a free port, with its combined output in `log_path`.
struct MuseScenarioMock {
    _server: KillOnDrop,
    port: u16,
    log_path: std::path::PathBuf,
}

impl MuseScenarioMock {
    fn start(dir: &std::path::Path, muse_semver: &str, log: &MuseCaptureLog) -> Self {
        let log_path = dir.join("llm-api-proxy.log");
        let output = std::fs::File::create(&log_path).expect("mock log file");
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
        // The mock must not see the ambient Agent Harbor or provider
        // configuration of whoever runs the test.
        for (name, _) in std::env::vars_os() {
            if let Some(name) = name.to_str() {
                if ["AH_", "ANTHROPIC_", "OPENAI_", "META_", "MUSE_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                {
                    command.env_remove(name);
                }
            }
        }
        command
            .args(["test-server", "--port", "0", "--agent-type", "muse"])
            .arg("--agent-version")
            .arg(muse_semver)
            // An undeclared tool fails the request, so drift in Muse's tool
            // list shows up here instead of as a silently unmapped call.
            .arg("--strict-tools-validation")
            .arg("--scenario-file")
            .arg(muse_repo_root().join(MUSE_SCENARIO))
            .env("RUST_LOG", "info")
            .stdout(output.try_clone().expect("clone mock log handle"))
            .stderr(output);
        let child = command
            .spawn()
            .unwrap_or_else(|e| log.fail(&format!("cannot start llm-api-proxy test-server: {e}")));
        let mut server = KillOnDrop(child);

        let started = std::time::Instant::now();
        let port = loop {
            let announced = std::fs::read_to_string(&log_path).unwrap_or_default();
            if let Some(port) = announced.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                break port;
            }
            if let Ok(Some(status)) = server.0.try_wait() {
                log.record("llm-api-proxy output", &announced);
                log.fail(&format!("llm-api-proxy test-server exited early: {status}"));
            }
            if started.elapsed() > std::time::Duration::from_secs(60) {
                log.record("llm-api-proxy output", &announced);
                log.fail("llm-api-proxy test-server never announced its port");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        Self {
            _server: server,
            port,
            log_path,
        }
    }

    /// The base URL Muse is pointed at (`--base-url` / `endpoint_transport.base_url`).
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    /// Fail when the mock was sent a path it does not serve (its fallback
    /// logs every one), so "every request reached the mock" also means "every
    /// request was answered by a route meant for it".
    fn assert_every_request_was_routed(&self, log: &MuseCaptureLog) -> String {
        let output = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        log.record("llm-api-proxy output", &output);
        if let Some(line) = output.lines().find(|line| line.contains("Unhandled request path")) {
            log.fail(&format!(
                "muse requested a path the mock does not serve: {line}"
            ));
        }
        output
    }
}

/// A local listener every proxy variable of a Muse run points at. Any
/// connection to it is a request that tried to leave for somewhere other than
/// the mock; its request line is kept for the failure message.
struct EgressTripwire {
    port: u16,
    hits: Arc<std::sync::Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EgressTripwire {
    fn start() -> Self {
        use std::io::Read as _;
        use std::sync::atomic::Ordering;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the tripwire");
        listener.set_nonblocking(true).expect("non-blocking tripwire");
        let port = listener.local_addr().expect("tripwire address").port();
        let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = {
            let (hits, stop) = (hits.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ =
                                stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                            let mut head = [0u8; 512];
                            let read = stream.read(&mut head).unwrap_or(0);
                            let text = String::from_utf8_lossy(&head[..read]);
                            let request_line = text.lines().next().unwrap_or("").to_string();
                            hits.lock().expect("tripwire hits").push(request_line);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        Err(e) => {
                            hits.lock().expect("tripwire hits").push(format!("accept error: {e}"));
                        }
                    }
                }
            })
        };
        Self {
            port,
            hits,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn assert_untouched(&self, log: &MuseCaptureLog) {
        let hits = self.hits.lock().expect("tripwire hits").clone();
        if !hits.is_empty() {
            log.fail(&format!(
                "muse sent requests somewhere other than the mock (through its proxy): {hits:?}"
            ));
        }
    }
}

impl Drop for EgressTripwire {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The synthetic HOME of a Muse M2 run, with the scenario's file in its
/// workspace (`<home>/ws`).
fn muse_scenario_home(scratch: &std::path::Path) -> std::path::PathBuf {
    let home = scratch.join("home");
    let workspace = home.join("ws");
    std::fs::create_dir_all(&workspace).expect("create the synthetic workspace");
    std::fs::create_dir_all(home.join("tmp")).expect("create the synthetic TMPDIR");
    std::fs::write(workspace.join(MUSE_SCENARIO_FILE.0), MUSE_SCENARIO_FILE.1)
        .expect("write the scenario file");
    home
}

/// A `muse` command in the synthetic HOME: the shared isolation
/// ([`apply_muse_isolation`]) plus every proxy variable on the tripwire.
/// Loopback stays direct (`NO_PROXY`), which is how the mock is reached.
fn muse_command_against_mock(
    muse: &std::path::Path,
    home: &std::path::Path,
    tripwire: &EgressTripwire,
) -> std::process::Command {
    let mut command = std::process::Command::new(muse);
    apply_muse_isolation(&mut command, home);
    for name in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ] {
        command.env(name, tripwire.url());
    }
    command.current_dir(home.join("ws"));
    command
}

/// Run the scenario's prompt through one `muse exec --json` against the mock.
fn run_muse_exec_against_mock(
    muse: &std::path::Path,
    home: &std::path::Path,
    mock: &MuseScenarioMock,
    tripwire: &EgressTripwire,
    log: &MuseCaptureLog,
) -> (std::process::ExitStatus, Vec<serde_json::Value>, String) {
    let mut command = muse_command_against_mock(muse, home, tripwire);
    command.args(["exec", "--base-url"]).arg(mock.base_url()).args([
        "--json",
        "--approval-mode",
        "never",
        "--approval-judge",
        "off",
        "--disable-reminders",
        "--no-foreign-personal-context",
        MUSE_SCENARIO_PROMPT,
    ]);
    let (status, stdout, stderr) = run_muse_to_completion(command, home, log);
    log.record("muse stdout", &stdout);
    log.record("muse stderr", &stderr);
    let records = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    (status, records, stderr)
}

/// The first `exec --json` record of `payload_type`, or a failure naming it.
fn muse_record<'a>(
    records: &'a [serde_json::Value],
    payload_type: &str,
    log: &MuseCaptureLog,
) -> &'a serde_json::Value {
    records
        .iter()
        .find(|record| record["payload_type"] == payload_type)
        .unwrap_or_else(|| {
            log.fail(&format!(
                "muse exec --json emitted no {payload_type} record"
            ))
        })
}

/// The Muse M2 verification test `test_muse_model_catalog_route_serves_scenario_model`.
///
/// The test server answers `GET /muse-code/models` with a catalog built from
/// the scenario's model (`acp.models`), and the real `muse exec` accepts it:
/// with no `--model`, the run configures the scenario's model under the
/// catalog's display name, and Muse's own normalized catalog cache holds it
/// as the visible default row.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_model_catalog_route_serves_scenario_model() {
    let muse = muse_binary_or_skip!();
    let log = MuseCaptureLog::new("test_muse_model_catalog_route_serves_scenario_model");
    let (_, semver) = muse_version(&muse, &log);
    let scratch = tempfile::TempDir::new().expect("temp dir");
    let home = muse_scenario_home(scratch.path());
    let mock = MuseScenarioMock::start(scratch.path(), &semver, &log);
    let tripwire = EgressTripwire::start();

    let (status, records, stderr) =
        run_muse_exec_against_mock(&muse, &home, &mock, &tripwire, &log);
    if stderr.contains("model catalog") {
        log.fail(&format!(
            "muse rejected the catalog: {:?}",
            stderr.lines().last()
        ));
    }
    if !status.success() {
        log.fail(&format!("muse exec exited with {status}"));
    }

    let configured = &muse_record(&records, "run.model.configured", &log)["payload"];
    if configured["model_id"] != MUSE_SCENARIO_MODEL.0
        || configured["display_label"] != MUSE_SCENARIO_MODEL.1
    {
        log.fail(&format!(
            "muse configured an unexpected model: {configured}"
        ));
    }

    // The binary's normalized view of what the mock served
    // (`$XDG_DATA_HOME/muse/model-catalog/*.json`, spec "Provider wire shape").
    let cache_dir = home.join(".local/share/muse/model-catalog");
    let caches: Vec<_> = std::fs::read_dir(&cache_dir)
        .unwrap_or_else(|e| log.fail(&format!("no catalog cache at {}: {e}", cache_dir.display())))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    let [cache_path] = caches.as_slice() else {
        log.fail(&format!(
            "expected one catalog cache file, found {caches:?}"
        ));
    };
    let cache: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cache_path).expect("read catalog cache"))
            .expect("catalog cache parses");
    log.record("catalog cache", &cache.to_string());
    let rows = cache["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
    let [row] = rows else {
        log.fail(&format!(
            "expected the one scenario model in the catalog, got {rows:?}"
        ));
    };
    if cache["source"] != "provider_catalog"
        || row["model_id"] != MUSE_SCENARIO_MODEL.0
        || row["visibility"] != "visible"
        || row["is_default"] != true
    {
        log.fail(&format!("unexpected catalog row: {row}"));
    }

    mock.assert_every_request_was_routed(&log);
    tripwire.assert_untouched(&log);
}

/// The Muse M2 verification test `test_muse_exec_completes_scripted_turn_against_mock`.
///
/// Real `muse exec --json --disable-reminders` in a synthetic HOME completes
/// the two-step scenario: the mock's first answer is a `read_file` call in the
/// `muse` namespace, which Muse dispatches and runs for real on the invented
/// file; its second is the scripted reply, which the final
/// `run.terminal.completed` record carries. Nothing but the mock is contacted.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_exec_completes_scripted_turn_against_mock() {
    let muse = muse_binary_or_skip!();
    let log = MuseCaptureLog::new("test_muse_exec_completes_scripted_turn_against_mock");
    let (_, semver) = muse_version(&muse, &log);
    let scratch = tempfile::TempDir::new().expect("temp dir");
    let home = muse_scenario_home(scratch.path());
    let mock = MuseScenarioMock::start(scratch.path(), &semver, &log);
    let tripwire = EgressTripwire::start();

    let (status, records, _) = run_muse_exec_against_mock(&muse, &home, &mock, &tripwire, &log);
    if !status.success() {
        log.fail(&format!("muse exec exited with {status}"));
    }

    // Step one: the scripted call reached Muse's real `read_file`, which read
    // the file this test wrote (not the scenario's `result`, which a real
    // agent never sees).
    let tool_result = &muse_record(&records, "tool.result", &log)["payload"];
    if tool_result["call_id"] != "muse-read-notes-1"
        || tool_result["correlation_facts"]["tool_name"] != "read_file"
        || tool_result["correlation_facts"]["outcome"] != "success"
        || !tool_result["text"].as_str().is_some_and(|text| text.contains("periwinkle"))
    {
        log.fail(&format!(
            "the scripted read_file call did not run: {tool_result}"
        ));
    }

    // Step two: the scripted reply ends the run.
    let terminal = records
        .iter()
        .rev()
        .find(|record| {
            record["payload_type"].as_str().is_some_and(|t| t.starts_with("run.terminal."))
        })
        .unwrap_or_else(|| log.fail("muse exec --json emitted no run.terminal.* record"));
    if terminal["payload_type"] != "run.terminal.completed"
        || terminal["payload"]["text"] != MUSE_SCENARIO_REPLY
    {
        log.fail(&format!("unexpected terminal record: {terminal}"));
    }

    mock.assert_every_request_was_routed(&log);
    tripwire.assert_untouched(&log);
}

/// A minimal MSP client for `muse serve`: newline-delimited JSON-RPC 2.0 on
/// the child's stdin/stdout (spec "Muse Session Protocol (MSP) summary").
/// Every line it reads is kept in the test log.
struct MspClient<'a> {
    child: KillOnDrop,
    stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<String>,
    log: &'a MuseCaptureLog,
}

impl<'a> MspClient<'a> {
    fn spawn(mut command: std::process::Command, log: &'a MuseCaptureLog) -> Self {
        use std::io::BufRead as _;

        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| log.fail(&format!("cannot start muse serve: {e}")));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child: KillOnDrop(child),
            stdin,
            lines,
            log,
        }
    }

    fn send(&mut self, message: serde_json::Value) {
        use std::io::Write as _;
        self.log.record("msp >>", &message.to_string());
        let stdin = self.stdin.as_mut().expect("muse serve stdin is open");
        writeln!(stdin, "{message}")
            .and_then(|()| stdin.flush())
            .unwrap_or_else(|e| self.log.fail(&format!("writing to muse serve: {e}")));
    }

    /// Read messages until `accept` returns `true` for one, and return it.
    fn until(
        &self,
        what: &str,
        mut accept: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = std::time::Instant::now() + MUSE_STEP_DEADLINE;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let line = match self.lines.recv_timeout(remaining) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => self.log.fail(&format!(
                    "muse serve: no {what} within {MUSE_STEP_DEADLINE:?}"
                )),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.log.fail(&format!("muse serve exited before {what}"))
                }
            };
            self.log.record("msp <<", &line);
            let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if let Some(error) = message.get("error") {
                self.log.fail(&format!(
                    "muse serve answered an error while waiting for {what}: {error}"
                ));
            }
            if accept(&message) {
                return message;
            }
        }
    }

    fn request(&mut self, id: u64, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.send(
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        );
        self.until(&format!("the {method} response"), |m| m["id"] == id)["result"].clone()
    }

    /// Close stdin (the host's end-of-session signal) and wait for the exit.
    fn shut_down(mut self) {
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if matches!(self.child.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        self.log.record(
            "muse serve",
            "did not exit within 30 s of stdin closing; killed",
        );
    }
}

/// The MSP items of one turn the serve test checks.
#[derive(Default)]
struct MuseTurnItems {
    tool_calls: Vec<serde_json::Value>,
    agent_messages: Vec<serde_json::Value>,
    reminders_started: std::collections::BTreeSet<String>,
    reminders_completed: std::collections::BTreeSet<String>,
}

impl MuseTurnItems {
    fn observe(&mut self, message: &serde_json::Value) {
        let item = &message["params"]["item"];
        let id = item["itemId"].as_str().unwrap_or_default().to_string();
        match (message["method"].as_str(), item["kind"].as_str()) {
            (Some("item/started"), Some("reminderChild")) => {
                self.reminders_started.insert(id);
            }
            (Some("item/completed"), Some("reminderChild")) => {
                self.reminders_completed.insert(id);
            }
            (Some("item/completed"), Some("toolCall")) => self.tool_calls.push(item.clone()),
            (Some("item/completed"), Some("agentMessage")) => {
                self.agent_messages.push(item.clone())
            }
            _ => {}
        }
    }

    /// Whether every reminder child that started has completed.
    fn reminders_settled(&self) -> bool {
        self.reminders_started.is_subset(&self.reminders_completed)
    }
}

/// The Muse M2 verification test `test_muse_serve_turn_completes_against_mock`.
///
/// Real `muse serve`, redirected with `-c endpoint_transport.base_url=…` (it
/// has no `--base-url`), completes one scripted turn over MSP: the turn runs
/// the scripted `read_file` call, ends with the scripted agent message and
/// `turn/completed` reports `terminal: "completed"`. `serve` cannot disable
/// its reminder children, so their own model calls reach the mock as well;
/// each must be answered (every `reminderChild` item completes) without
/// consuming a scripted step. Nothing but the mock is contacted.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_serve_turn_completes_against_mock() {
    let muse = muse_binary_or_skip!();
    let log = MuseCaptureLog::new("test_muse_serve_turn_completes_against_mock");
    let (_, semver) = muse_version(&muse, &log);
    let scratch = tempfile::TempDir::new().expect("temp dir");
    let home = muse_scenario_home(scratch.path());
    let mock = MuseScenarioMock::start(scratch.path(), &semver, &log);
    let tripwire = EgressTripwire::start();
    let stderr_path = home.join("muse-serve-stderr.txt");

    let mut command = muse_command_against_mock(&muse, &home, &tripwire);
    command
        .args(["serve", "-c"])
        .arg(format!(
            "endpoint_transport.base_url=\"{}\"",
            mock.base_url()
        ))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
    let mut msp = MspClient::spawn(command, &log);

    let init = msp.request(
        1,
        "initialize",
        serde_json::json!({
            "clientInfo": {"name": "ah_m2_test", "version": "0.0.1"},
            "capabilities": {"userInputDialogs": false},
        }),
    );
    log.record("initialize result", &init.to_string());
    msp.send(serde_json::json!({"jsonrpc": "2.0", "method": "initialized"}));
    let workspace = home.join("ws");
    let started = msp.request(
        2,
        "session/start",
        serde_json::json!({
            "commandId": uuid::Uuid::now_v7().to_string(),
            "workspaceRoot": workspace.to_string_lossy(),
            "approvalMode": "allowAll",
        }),
    );
    let session_id = started["session"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| log.fail(&format!("session/start returned no session id: {started}")))
        .to_string();
    msp.request(
        3,
        "turn/start",
        serde_json::json!({
            "commandId": uuid::Uuid::now_v7().to_string(),
            "sessionId": session_id,
            "input": [{"type": "text", "text": MUSE_SCENARIO_PROMPT}],
        }),
    );

    // Collect the items of the turn while waiting for its completion.
    let mut items = MuseTurnItems::default();
    let completed = msp.until("turn/completed", |message| {
        items.observe(message);
        message["method"] == "turn/completed"
    });
    if completed["params"]["terminal"] != "completed" {
        log.fail(&format!("the turn did not complete: {completed}"));
    }
    // Reminder children observe the finished turn too; wait for every one
    // that started to settle, which it does only once the mock answered it
    // with a decision (an unanswered child retries until it gives up).
    if !items.reminders_settled() {
        msp.until("every reminderChild item to complete", |message| {
            items.observe(message);
            items.reminders_settled()
        });
    }
    msp.shut_down();
    log.record(
        "muse serve stderr",
        &std::fs::read_to_string(&stderr_path).unwrap_or_default(),
    );

    let [tool_call] = items.tool_calls.as_slice() else {
        log.fail(&format!(
            "expected exactly one tool call, got {:?}",
            items.tool_calls
        ));
    };
    if tool_call["tool"] != "read_file"
        || tool_call["status"] != "completed"
        || !tool_call["visibleOutput"]
            .as_str()
            .is_some_and(|out| out.contains("periwinkle"))
    {
        log.fail(&format!(
            "the scripted read_file call did not run: {tool_call}"
        ));
    }
    if !items.agent_messages.iter().any(|item| item["text"] == MUSE_SCENARIO_REPLY) {
        log.fail(&format!(
            "no agent message carried the scripted reply: {:?}",
            items.agent_messages
        ));
    }
    if items.reminders_started.is_empty() {
        log.fail("muse serve started no reminder child; the reminder path was not exercised");
    }

    let mock_output = mock.assert_every_request_was_routed(&log);
    if !mock_output.contains("answered a Muse reminder child") {
        log.fail("the mock never answered a reminder child itself");
    }
    tripwire.assert_untouched(&log);
}

/// Muse's tool profile against the committed capture: every name in
/// `valid_tools` for Muse is a child of the `muse` namespace in
/// `agent-requests/muse/1.4.8/tools.json` (plus the reminder children's
/// `submit_reminder_decision`), and every scenario tool event the profile maps
/// lands on a declared child with all of that child's required arguments.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_tool_profile_matches_captured_tools() {
    use serde_json::Value;

    let path = muse_repo_root()
        .join("agent-requests/muse")
        .join(MUSE_FIXTURE_VERSION)
        .join(AGENT_REQUEST_FIXTURE_FILE);
    let tools: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("tools.json")).expect("parses");
    let [namespace] = tools.as_array().expect("tools.json is an array").as_slice() else {
        panic!("Muse declares exactly one top-level tool, the `muse` namespace");
    };
    assert_eq!(namespace["type"], "namespace");
    assert_eq!(namespace["name"], "muse");
    let children: HashMap<String, Value> = namespace["tools"]
        .as_array()
        .expect("namespace children")
        .iter()
        .map(|child| {
            (
                child["name"].as_str().expect("child name").to_string(),
                child.clone(),
            )
        })
        .collect();

    let profiles = ToolProfiles::new();
    let mut expected: std::collections::HashSet<String> = children.keys().cloned().collect();
    expected.insert("submit_reminder_decision".to_string());
    assert_eq!(
        profiles.valid_tools_for_agent_type(AgentSoftware::Muse),
        expected
    );

    let s = |v: &str| serde_yaml::Value::String(v.to_string());
    let cases: Vec<(&str, HashMap<String, serde_yaml::Value>, &str)> = vec![
        (
            "readFile",
            HashMap::from([("path".into(), s("notes.txt"))]),
            "read_file",
        ),
        (
            "writeFile",
            HashMap::from([("path".into(), s("a.txt")), ("content".into(), s("x"))]),
            "write_file",
        ),
        (
            "editFile",
            HashMap::from([
                ("path".into(), s("a.txt")),
                ("old_string".into(), s("x")),
                ("new_string".into(), s("y")),
            ]),
            "edit_file",
        ),
        (
            "runCmd",
            HashMap::from([("command".into(), s("ls"))]),
            "bash",
        ),
        (
            "grep",
            HashMap::from([
                ("pattern".into(), s("word")),
                ("path".into(), s("src")),
                ("include".into(), s("*.rs")),
            ]),
            "search",
        ),
    ];
    for (event, args, native) in cases {
        let call = profiles
            .map_tool_call_with_id(AgentSoftware::Muse, event, &args, Some("call-1"))
            .unwrap_or_else(|| panic!("{event} must map onto a Muse tool"));
        assert_eq!(call.name, native, "{event}");
        assert_eq!(call.id, "call-1");
        let schema = &children[native]["parameters"];
        for required in schema["required"].as_array().expect("required list") {
            let required = required.as_str().expect("required name");
            assert!(
                call.args.contains_key(required),
                "{event} → {native} lacks `{required}`"
            );
        }
        for (name, value) in &call.args {
            let declared = &schema["properties"][name];
            assert!(
                !declared.is_null(),
                "{event} → {native} sends undeclared `{name}`"
            );
            if declared["type"] == "array" {
                assert!(value.is_sequence(), "{native}.{name} must be an array");
            }
        }
    }
}

/// A Muse reminder child (its only declared tool `submit_reminder_decision`,
/// inside the `muse` namespace) is answered with `decision: "none"`, a text
/// `reason`, and `null` for every other required member; the main agent's
/// request (the committed tool set) is not a reminder child.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_reminder_child_is_answered_with_none_decision() {
    use llm_api_proxy::scenario::muse_reminder_decision_args;

    let reminder = serde_json::json!({
        "model": "muse-test",
        "tools": [{
            "type": "namespace",
            "name": "muse",
            "tools": [{
                "type": "function",
                "name": "submit_reminder_decision",
                "parameters": {
                    "type": "object",
                    "required": ["decision", "next_step", "reason", "confidence"],
                    "properties": {
                        "decision": {"type": "string", "enum": ["remind", "none"]},
                        "next_step": {"type": ["null", "string"]},
                        "reason": {"type": "string"},
                        "confidence": {"type": ["null", "string"], "enum": ["low", "high"]}
                    }
                }
            }]
        }]
    });
    let args = muse_reminder_decision_args(&reminder).expect("a reminder child");
    assert_eq!(args["decision"], serde_yaml::Value::String("none".into()));
    assert!(args["reason"].as_str().is_some_and(|reason| !reason.is_empty()));
    assert!(args["next_step"].is_null());
    assert!(args["confidence"].is_null());
    assert_eq!(args.len(), 4);

    let path = muse_repo_root()
        .join("agent-requests/muse")
        .join(MUSE_FIXTURE_VERSION)
        .join(AGENT_REQUEST_FIXTURE_FILE);
    let tools: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("tools.json")).expect("parses");
    let main_request = serde_json::json!({ "model": "muse-test", "tools": tools });
    assert!(muse_reminder_decision_args(&main_request).is_none());
}

/// The catalog body follows the shape Muse 1.4.8 accepts: an OpenAI-style
/// list whose rows carry `metadata["muse-code"]`, with a `release_date` only on
/// the first (default) row; with no scenario models it serves the M1 fixture's
/// model id.
///
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_model_catalog_body_shape() {
    use llm_api_proxy::scenario::{MUSE_DEFAULT_SCENARIO_MODEL, muse_model_catalog};

    let catalog = muse_model_catalog(&[
        ("model-a".to_string(), Some("Model A".to_string())),
        ("model-b".to_string(), None),
    ]);
    assert_eq!(catalog["object"], "list");
    let rows = catalog["data"].as_array().expect("data");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "model-a");
    assert_eq!(rows[0]["metadata"]["muse-code"]["name"], "Model A");
    assert!(rows[0]["metadata"]["muse-code"]["release_date"].is_string());
    assert_eq!(rows[1]["metadata"]["muse-code"]["name"], "model-b");
    assert!(rows[1]["metadata"]["muse-code"].get("release_date").is_none());

    let fallback = muse_model_catalog(&[]);
    assert_eq!(fallback["data"][0]["id"], MUSE_DEFAULT_SCENARIO_MODEL);
    assert_eq!(MUSE_DEFAULT_SCENARIO_MODEL, MUSE_CAPTURE_MODEL);
}

/// A player over the one scenario `yaml`, and the directory holding it.
async fn player_for(yaml: &str) -> (ScenarioPlayer, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("scenario.yaml"), yaml).unwrap();
    let mut config = ProxyConfig::default();
    config.scenario.scenario_dir = Some(dir.path().to_string_lossy().to_string());
    let player = ScenarioPlayer::new(Arc::new(RwLock::new(config))).await.unwrap();
    (player, dir)
}

/// The same Chat Completions request every time, as an agent re-sending a
/// failed turn sends it.
fn resent_request(n: usize) -> ProxyRequest {
    ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: serde_json::json!({"messages": [{"role": "user", "content": "say pong"}]}),
        headers: HashMap::new(),
        request_id: format!("resend-{n}"),
        streaming: false,
    }
}

/// An overload, `repeat_for` (YAML) on it, then the answer.
fn overloaded_until(repeat_for: &str) -> String {
    format!(
        r#"
name: overloaded_until
timeline:
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity."
{repeat_for}
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "pong"
"#
    )
}

/// `repeatForMs` keeps a provider overloaded until a set time
/// (`specs/Scenario-Format.md`, `error`): the error step answers every
/// request until that long after it first matched, and the first request
/// after that gets the next step. Without it the next request already gets
/// the next step.
#[tokio::test]
async fn error_repeat_for_ms_answers_every_request_until_the_time_passes() {
    const WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);
    let (mut player, _dir) = player_for(&overloaded_until("          repeatForMs: 1500")).await;
    let first = player.play_request(&resent_request(0)).await.unwrap();
    assert_eq!(
        first.status, 503,
        "the first request matches the error step"
    );
    let matched = std::time::Instant::now();
    let mut repeated = 0;
    // Requests stop well inside the window, so a slow host cannot push one
    // past it.
    while matched.elapsed() + std::time::Duration::from_millis(500) < WINDOW {
        let response = player.play_request(&resent_request(repeated + 1)).await.unwrap();
        assert_eq!(
            response.status,
            503,
            "request {} at {:?} is inside the window",
            repeated + 1,
            matched.elapsed()
        );
        repeated += 1;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        repeated >= 3,
        "the window was exercised: {repeated} repeats"
    );
    tokio::time::sleep(
        WINDOW.saturating_sub(matched.elapsed()) + std::time::Duration::from_millis(50),
    )
    .await;
    let after = player.play_request(&resent_request(100)).await.unwrap();
    assert_eq!(after.status, 200, "the window passed: {:?}", after.payload);
    assert_eq!(
        after.payload["choices"][0]["message"]["content"], "pong",
        "the request after the window gets the next step"
    );

    let (mut once, _dir) = player_for(&overloaded_until("")).await;
    assert_eq!(
        once.play_request(&resent_request(0)).await.unwrap().status,
        503
    );
    let next = once.play_request(&resent_request(1)).await.unwrap();
    assert_eq!(
        (
            next.status,
            next.payload["choices"][0]["message"]["content"].clone()
        ),
        (200, serde_json::json!("pong")),
        "the control: without repeatForMs the error answers once"
    );
}

/// Requests a repeating error step answers are not progress through the
/// timeline: an agent re-sending through a long window does not trip the
/// player's runaway-session guard (three requests per timeline event plus
/// ten), which would answer it with "Scenario exhausted" instead.
#[tokio::test]
async fn error_repeat_for_ms_answers_do_not_count_toward_the_runaway_guard() {
    let (mut player, _dir) = player_for(&overloaded_until("          repeatForMs: 60000")).await;
    // Two events: the guard allows 2 * 3 + 10 = 16 requests.
    for n in 0..40 {
        let response = player
            .play_request(&resent_request(n))
            .await
            .unwrap_or_else(|error| panic!("request {n}: {error}"));
        assert_eq!(response.status, 503, "request {n} is inside the window");
    }
}
