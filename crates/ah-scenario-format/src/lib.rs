// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-Format parser and playback utilities shared across Agent Harbor components.

pub mod agent_question;
mod error;
pub mod fleet;
mod loader;
mod matching;
mod model;
mod playback;
pub mod session_state;

pub use error::{Result, ScenarioError};
pub use fleet::{
    FleetEvent, FleetEventEntry, FleetScenario, FleetSession, is_fleet_scenario_document,
    is_fleet_scenario_file,
};
pub use loader::{FleetScenarioRecord, ScenarioLoader, ScenarioRecord, ScenarioSource};
pub use matching::{MatchedScenario, ScenarioMatcher};
pub use model::*;
pub use playback::{
    PlaybackEvent, PlaybackEventKind, PlaybackIterator, PlaybackOptions, TimelinePosition,
};

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use tempfile::tempdir;

    use super::*;

    const SAMPLE: &str = r#"
name: demo
initialPrompt: "Fix the failing tests"
timeline:
  - llmResponse:
      - think:
          - relativeTime: 100
            content: "Looking into the issue"
  - agentToolUse:
      toolName: runCmd
      args:
        cmd: "npm test"
      progress:
        - relativeTime: 200
          content: "Running tests"
      result: "All tests passed"
      status: "ok"
  - baseTimeDelta: 500
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "All good now"
  - complete: true
"#;

    const CONTROL: &str = r#"
name: control
initialPrompt: "Demonstrate control events"
timeline:
  - llmResponse:
      - think:
          - relativeTime: 100
            content: "Booting"
  - baseTimeDelta: 900
  - userInputs:
      - relativeTime: 1000
        input: "hello world"
        target: tui
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Response after a second"
  - assert:
      text:
        contains:
          - "Done"
  - complete: true
"#;

    const NEW_USER_INPUTS: &str = r#"
name: new_user_inputs
timeline:
  - baseTimeDelta: 100
  - userInputs:
      - relativeTime: 150
        input: "hello modern world"
        target: "tui"
  - complete: true
"#;

    const INVALID_USER_INPUTS: &str = r#"
name: invalid_user_inputs
timeline:
  - llmResponse:
      - think:
          - relativeTime: 100
            content: "wait"
  - userInputs:
      - relativeTime: 50
        input: "too early"
"#;

    const USER_INPUT_PROMPT: &str = r#"
name: user_prompt_demo
acp:
  capabilities:
    loadSession: true
timeline:
  - userInputs:
      - relativeTime: 0
        input: "before boundary"
  - baseTimeDelta: 0
  - sessionStart:
      sessionId: "test-session"
  - userInputs:
      - relativeTime: 0
        input: "after boundary"
"#;

    /// Verifies scenario parsing and playback iterator produces expected event types.
    #[test]
    fn load_and_iterate_scenario() {
        let scenario: Scenario = serde_yaml::from_str(SAMPLE).expect("parse scenario");
        assert_eq!(scenario.name, "demo");
        assert_eq!(
            scenario.initial_prompt.as_deref(),
            Some("Fix the failing tests")
        );
        assert_eq!(scenario.timeline.len(), 5);

        let iterator = PlaybackIterator::new(&scenario, PlaybackOptions::default())
            .expect("build playback iterator");
        let events: Vec<_> = iterator.collect();
        assert!(events.iter().any(|e| matches!(e.kind, PlaybackEventKind::Thinking { .. })));
        assert!(events.iter().any(|e| matches!(e.kind, PlaybackEventKind::ToolStart { .. })));
        assert!(events.iter().any(|e| matches!(e.kind, PlaybackEventKind::Complete)));
    }

    /// Verifies that ScenarioLoader loads scenarios from directory sources.
    #[test]
    fn loader_reads_directory_sources() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("demo.yaml");
        fs::write(&file_path, SAMPLE).expect("write sample");

        let loader =
            ScenarioLoader::from_sources([ScenarioSource::Directory(dir.path().to_path_buf())])
                .expect("load");
        assert_eq!(loader.scenarios().len(), 1);
        assert_eq!(loader.scenarios()[0].scenario.name, "demo");
        assert_eq!(loader.scenarios()[0].path, file_path);
    }

    /// Verifies that ScenarioMatcher selects the scenario with closest matching prompt.
    #[test]
    fn matcher_prefers_closest_prompt() {
        let scenario_a: Scenario = serde_yaml::from_str(SAMPLE).unwrap();
        let mut scenario_b = scenario_a.clone();
        scenario_b.name = "other".into();
        scenario_b.initial_prompt = Some("Implement OAuth login".into());

        let records = vec![
            ScenarioRecord {
                scenario: scenario_a,
                path: PathBuf::from("a.yaml"),
            },
            ScenarioRecord {
                scenario: scenario_b,
                path: PathBuf::from("b.yaml"),
            },
        ];

        let matcher = ScenarioMatcher::new(&records);
        let matched = matcher.best_match("Please fix failing unit tests").expect("match scenario");
        assert_eq!(matched.scenario.name, "demo");
    }

    /// Verifies matcher returns a scenario even when no initial prompts are defined.
    #[test]
    fn matcher_falls_back_when_no_initial_prompts() {
        let mut scenario_a: Scenario = serde_yaml::from_str(SAMPLE).unwrap();
        scenario_a.initial_prompt = None;
        let records = vec![ScenarioRecord {
            scenario: scenario_a.clone(),
            path: PathBuf::from("a.yaml"),
        }];
        let matcher = ScenarioMatcher::new(&records);
        let matched = matcher.best_match("anything").expect("match");
        assert_eq!(matched.scenario.name, scenario_a.name);
    }

    /// Verifies effective_initial_prompt uses user inputs after session boundary.
    #[test]
    fn effective_initial_prompt_prefers_post_boundary_user_inputs() {
        let scenario: Scenario = serde_yaml::from_str(USER_INPUT_PROMPT).unwrap();
        assert_eq!(
            scenario.effective_initial_prompt().as_deref(),
            Some("after boundary")
        );
    }

    /// Verifies matcher uses effective_initial_prompt for matching when available.
    #[test]
    fn matcher_uses_effective_prompt_when_available() {
        let scenario: Scenario = serde_yaml::from_str(USER_INPUT_PROMPT).unwrap();
        let records = vec![ScenarioRecord {
            scenario,
            path: PathBuf::from("a.yaml"),
        }];

        let matcher: ScenarioMatcher<'_> = ScenarioMatcher::new(&records);
        let matched = matcher.best_match("after boundary").expect("match scenario");
        assert_eq!(matched.scenario.name, "user_prompt_demo");
    }

    /// Verifies playback speed multiplier correctly scales event timestamps.
    #[test]
    fn playback_speed_adjusts_schedule() {
        let scenario: Scenario = serde_yaml::from_str(SAMPLE).unwrap();
        let fast = PlaybackIterator::new(
            &scenario,
            PlaybackOptions {
                speed_multiplier: 0.1,
            },
        )
        .unwrap();
        let slow = PlaybackIterator::new(
            &scenario,
            PlaybackOptions {
                speed_multiplier: 2.0,
            },
        )
        .unwrap();

        let fast_last = fast.last().unwrap();
        let slow_last = slow.last().unwrap();
        assert!(fast_last.at_ms < slow_last.at_ms);
    }

    /// Verifies playback emits both userInputs and assert events.
    #[test]
    fn playback_honors_control_and_user_events() {
        let scenario: Scenario = serde_yaml::from_str(CONTROL).unwrap();
        let events: Vec<_> =
            PlaybackIterator::new(&scenario, PlaybackOptions::default()).unwrap().collect();
        let mut saw_user_input = false;
        let mut saw_assert = false;
        for event in &events {
            match &event.kind {
                PlaybackEventKind::UserInput { .. } => saw_user_input = true,
                PlaybackEventKind::Assert(_) => saw_assert = true,
                _ => {}
            }
        }
        assert!(saw_user_input, "userInputs should emit playback events");
        assert!(saw_assert, "assert blocks should emit playback events");
    }

    /// Verifies playback correctly handles object-style user input entries.
    #[test]
    fn playback_supports_object_user_inputs() {
        let scenario: Scenario = serde_yaml::from_str(NEW_USER_INPUTS).unwrap();
        let events: Vec<_> =
            PlaybackIterator::new(&scenario, PlaybackOptions::default()).unwrap().collect();
        let mut user_at = None;
        for event in &events {
            if let PlaybackEventKind::UserInput { value, target } = &event.kind {
                user_at = Some((event.at_ms, value.clone(), target.clone()));
            }
        }
        let (at_ms, value, target) = user_at.expect("user input emitted");
        assert_eq!(at_ms, 150);
        assert_eq!(value, "hello modern world");
        assert_eq!(target.as_deref(), Some("tui"));
    }

    /// Verifies playback rejects user inputs with non-monotonic timestamps.
    #[test]
    fn playback_rejects_non_monotonic_user_inputs() {
        let scenario: Scenario = serde_yaml::from_str(INVALID_USER_INPUTS).unwrap();
        let err = PlaybackIterator::new(&scenario, PlaybackOptions::default());
        match err {
            Ok(_) => panic!("expected playback to fail"),
            Err(e) => {
                let msg = format!("{}", e);
                assert!(
                    msg.contains("userInputs relativeTime 50 is earlier"),
                    "unexpected error message: {msg}"
                );
            }
        }
    }

    /// Verifies validation of text, image, resource, and embedded content blocks.
    #[test]
    fn validate_content_blocks() {
        use model::validation;
        use model::{ContentAnnotation, EmbeddedResource, RichContentBlock};

        // Valid text content
        let text_block = RichContentBlock::Text {
            text: "Hello world".to_string(),
            annotations: Some(vec![ContentAnnotation {
                priority: Some(0.8),
                audience: None,
                metadata: None,
            }]),
        };
        assert!(validation::validate_rich_content_block(&text_block, None).is_ok());

        // Invalid empty text
        let empty_text = RichContentBlock::Text {
            text: "".to_string(),
            annotations: None,
        };
        assert!(validation::validate_rich_content_block(&empty_text, None).is_err());

        // Valid image content
        let image_block = RichContentBlock::Image {
            mime_type: "image/png".to_string(),
            path: None,
            data: Some("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".to_string()),
        };
        assert!(validation::validate_rich_content_block(&image_block, None).is_ok());

        // Invalid image MIME type
        let invalid_image = RichContentBlock::Image {
            mime_type: "text/plain".to_string(),
            path: None,
            data: Some("data".to_string()),
        };
        assert!(validation::validate_rich_content_block(&invalid_image, None).is_err());

        // Valid resource link
        let resource_link = RichContentBlock::ResourceLink {
            uri: "file:///workspace/README.md".to_string(),
            name: "README.md".to_string(),
            mime_type: Some("text/markdown".to_string()),
            title: None,
            description: None,
            size: Some(1024),
            annotations: None,
        };
        assert!(validation::validate_rich_content_block(&resource_link, None).is_ok());

        // Invalid resource link (empty URI)
        let invalid_link = RichContentBlock::ResourceLink {
            uri: "".to_string(),
            name: "test".to_string(),
            mime_type: None,
            title: None,
            description: None,
            size: None,
            annotations: None,
        };
        assert!(validation::validate_rich_content_block(&invalid_link, None).is_err());

        // Valid embedded resource
        let embedded_resource = RichContentBlock::Resource {
            resource: EmbeddedResource {
                uri: "file:///workspace/code.py".to_string(),
                mime_type: "text/x-python".to_string(),
                text: Some("print('hello')".to_string()),
            },
        };
        assert!(validation::validate_rich_content_block(&embedded_resource, None).is_ok());
    }

    /// Verifies content blocks require appropriate ACP capabilities to be enabled.
    #[test]
    fn validate_capability_requirements() {
        use model::validation;
        use model::{AcpPromptCapabilities, RichContentBlock};

        let image_block = RichContentBlock::Image {
            mime_type: "image/png".to_string(),
            path: None,
            data: Some("data".to_string()),
        };

        // Should fail without image capability
        let no_caps = Some(AcpPromptCapabilities {
            image: Some(false),
            audio: None,
            embedded_context: None,
        });
        assert!(
            validation::validate_content_capabilities(std::slice::from_ref(&image_block), &no_caps)
                .is_err()
        );

        // Should pass with image capability
        let image_caps = Some(AcpPromptCapabilities {
            image: Some(true),
            audio: None,
            embedded_context: None,
        });
        assert!(validation::validate_content_capabilities(&[image_block], &image_caps).is_ok());
    }

    /// Verifies ACP config validation including MCP server name requirements.
    #[test]
    fn validate_acp_config() {
        use model::{
            AcpCapabilities, AcpConfig, AcpMcpCapabilities, McpServerConfig, SessionStartData,
            TimelineEvent,
        };

        // Valid ACP config with MCP server
        let valid_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: Some(true),
                prompt_capabilities: None,
                mcp_capabilities: Some(AcpMcpCapabilities {
                    http: Some(true),
                    sse: Some(false),
                }),
            }),
            cwd: Some("/tmp/workspace".to_string()),
            mcp_servers: Some(vec![McpServerConfig {
                name: "filesystem".to_string(),
                command: Some("/usr/bin/mcp-server-filesystem".to_string()),
                args: Some(vec!["/tmp/workspace".to_string()]),
                env: Some([("PATH".to_string(), "/usr/bin".to_string())].into()),
            }]),
            unstable: None,
            models: None,
            real_time: None,
        };

        let scenario = Scenario {
            participants: Vec::new(),
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(valid_config),
            timeline: vec![
                TimelineEvent::SessionStart {
                    meta: None,
                    session_start: SessionStartData {
                        session_id: None,
                        expected_prompt_response: None,
                    },
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario.validate_acp_requirements().is_ok());

        // Invalid ACP config - empty server name
        let invalid_config = AcpConfig {
            capabilities: None,
            cwd: None,
            mcp_servers: Some(vec![McpServerConfig {
                name: "".to_string(),
                command: Some("/usr/bin/cmd".to_string()),
                args: None,
                env: None,
            }]),
            unstable: None,
            models: None,
            real_time: None,
        };

        let invalid_scenario = Scenario {
            participants: Vec::new(),
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(invalid_config),
            timeline: vec![],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(invalid_scenario.validate_acp_requirements().is_err());
    }

    /// Verifies setModel timeline event requires unstable flag to be enabled.
    #[test]
    fn validate_setmodel_requires_unstable() {
        use model::{AcpConfig, SetModelData, TimelineEvent};

        // setModel without unstable flag should fail
        let config_without_unstable = AcpConfig {
            capabilities: None,
            cwd: None,
            mcp_servers: None,
            unstable: Some(false),
            models: None,
            real_time: None,
        };

        let scenario_without_unstable = Scenario {
            participants: Vec::new(),
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(config_without_unstable),
            timeline: vec![
                TimelineEvent::SetModel {
                    meta: None,
                    set_model: SetModelData {
                        model_id: "claude-3-sonnet".to_string(),
                    },
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_without_unstable.validate_acp_requirements().is_err());

        // setModel with unstable flag should succeed
        let config_with_unstable = AcpConfig {
            capabilities: None,
            cwd: None,
            mcp_servers: None,
            unstable: Some(true),
            models: None,
            real_time: None,
        };

        let scenario_with_unstable = Scenario {
            participants: Vec::new(),
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(config_with_unstable),
            timeline: vec![
                TimelineEvent::SetModel {
                    meta: None,
                    set_model: SetModelData {
                        model_id: "claude-3-sonnet".to_string(),
                    },
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_with_unstable.validate_acp_requirements().is_ok());
    }

    /// Verifies permission request validation including decision and granted fields.
    #[test]
    fn validate_agent_permission_request() {
        use model::{AgentPermissionRequestData, PermissionOption, TimelineEvent, UserDecision};

        // Test that permission request validation is called during scenario validation
        let request_data = AgentPermissionRequestData {
            session_id: None,
            tool_call: None,
            options: Some(vec![PermissionOption {
                id: "allow".to_string(),
                label: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            }]),
            decision: Some(UserDecision {
                outcome: "selected".to_string(),
                option_id: Some("allow".to_string()),
            }),
            granted: None,
        };

        let scenario = Scenario {
            participants: Vec::new(),
            name: "test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: None,
            timeline: vec![
                TimelineEvent::AgentPermissionRequest {
                    agent_permission_request: request_data,
                    meta: None,
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario.validate_acp_requirements().is_ok());

        // Valid permission request with explicit decision
        let valid_request = AgentPermissionRequestData {
            session_id: None,
            tool_call: None,
            options: Some(vec![
                PermissionOption {
                    id: "allow".to_string(),
                    label: "Allow once".to_string(),
                    kind: "allow_once".to_string(),
                },
                PermissionOption {
                    id: "deny".to_string(),
                    label: "Deny once".to_string(),
                    kind: "reject_once".to_string(),
                },
            ]),
            decision: Some(UserDecision {
                outcome: "selected".to_string(),
                option_id: Some("allow".to_string()),
            }),
            granted: None,
        };

        assert!(valid_request.validate().is_ok());
        let effective = valid_request.effective_decision().unwrap();
        assert_eq!(effective.outcome, "selected");
        assert_eq!(effective.option_id, Some("allow".to_string()));

        // Valid permission request with granted shorthand
        let shorthand_request = AgentPermissionRequestData {
            session_id: None,
            tool_call: None,
            options: Some(vec![PermissionOption {
                id: "allow".to_string(),
                label: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            }]),
            decision: None,
            granted: Some(true),
        };

        assert!(shorthand_request.validate().is_ok());
        let effective = shorthand_request.effective_decision().unwrap();
        assert_eq!(effective.outcome, "selected");
        assert_eq!(effective.option_id, Some("allow".to_string()));

        // Invalid - unknown permission kind
        let invalid_kind = AgentPermissionRequestData {
            session_id: None,
            tool_call: None,
            options: Some(vec![PermissionOption {
                id: "invalid".to_string(),
                label: "Invalid".to_string(),
                kind: "invalid_kind".to_string(),
            }]),
            decision: Some(UserDecision {
                outcome: "selected".to_string(),
                option_id: Some("invalid".to_string()),
            }),
            granted: None,
        };

        assert!(invalid_kind.validate().is_err());

        // Invalid - decision without granted, but also granted
        let conflicting_fields = AgentPermissionRequestData {
            session_id: None,
            tool_call: None,
            options: Some(vec![]),
            decision: Some(UserDecision {
                outcome: "cancelled".to_string(),
                option_id: None,
            }),
            granted: Some(true),
        };

        assert!(conflicting_fields.validate().is_err());
    }

    /// Verifies parsing sessionStart with expectedPromptResponse and usage data.
    #[test]
    fn parse_session_start_with_expected_prompt_response() {
        use model::SessionStartData;

        let yaml = r#"
sessionId: "test-session-123"
expectedPromptResponse:
  sessionId: "test-session-123"
  stopReason: "end_turn"
  usage:
    inputTokens: 150
    outputTokens: 75
    totalTokens: 225
"#;

        let parsed: SessionStartData = serde_yaml::from_str(yaml).unwrap();

        assert_eq!(parsed.session_id, Some("test-session-123".to_string()));

        let expected = parsed.expected_prompt_response.unwrap();
        assert_eq!(expected.session_id, Some("test-session-123".to_string()));
        assert_eq!(expected.stop_reason, Some("end_turn".to_string()));

        let usage = expected.usage.unwrap();
        assert_eq!(usage.input_tokens, Some(150));
        assert_eq!(usage.output_tokens, Some(75));
        assert_eq!(usage.total_tokens, Some(225));
    }

    /// Verifies userInputs with expectedResponse field passes validation.
    #[test]
    fn user_inputs_expected_response_validates() {
        let yaml = r#"
name: expected_response_user_inputs
timeline:
  - userInputs:
      - relativeTime: 0
        input: "hello"
        expectedResponse:
          stopReason: "completed"
          usage:
            inputTokens: 1
            outputTokens: 2
            totalTokens: 3
    "#;

        let scenario: Scenario = serde_yaml::from_str(yaml).unwrap();
        assert!(scenario.validate_acp_requirements().is_ok());
    }

    /// Verifies initialize event rejects non-mapping meta values.
    #[test]
    fn initialize_meta_must_be_mapping() {
        use model::{ClientCapabilities, FilesystemCapabilities, InitializeData, TimelineEvent};

        let scenario = Scenario {
            participants: Vec::new(),
            name: "init_meta".into(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            fleet: None,
            timeline: vec![
                TimelineEvent::Initialize {
                    initialize: InitializeData {
                        protocol_version: 1,
                        client_capabilities: ClientCapabilities {
                            fs: Some(FilesystemCapabilities {
                                read_text_file: Some(true),
                                write_text_file: Some(true),
                            }),
                            terminal: Some(true),
                        },
                        client_info: None,
                        meta: Some(serde_yaml::Value::String("oops".into())),
                        expected_response: None,
                    },
                }
                .into(),
            ],
            expect: None,
        };

        assert!(scenario.validate_acp_requirements().is_err());
    }

    /// Verifies baseline capabilities are always allowed; extended require enablement.
    #[test]
    fn validate_acp_capability_baseline() {
        use model::{
            AcpCapabilities, AcpConfig, AcpPromptCapabilities, AssistantStep, ContentBlock,
            RichContentBlock,
        };

        // Test that baseline capabilities (text, resource_link) are always allowed
        let baseline_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: None,
                prompt_capabilities: Some(AcpPromptCapabilities {
                    image: Some(false),
                    audio: Some(false),
                    embedded_context: Some(false),
                }),
                mcp_capabilities: None,
            }),
            cwd: None,
            mcp_servers: None,
            unstable: None,
            models: None,
            real_time: None,
        };

        let scenario_with_baseline = Scenario {
            participants: Vec::new(),
            name: "baseline_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(baseline_config),
            timeline: vec![
                TimelineEvent::LlmResponse {
                    meta: None,
                    llm_response: vec![ResponseElement::Assistant {
                        assistant: vec![AssistantStep {
                            relative_time: 100,
                            content: ContentBlock::Text("Hello world".to_string()),
                        }],
                    }],
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_with_baseline.validate_acp_requirements().is_ok());

        // Test that extended capabilities require explicit enablement
        let extended_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: None,
                prompt_capabilities: Some(AcpPromptCapabilities {
                    image: Some(false),            // Image not supported
                    audio: Some(true),             // Audio supported
                    embedded_context: Some(false), // Embedded not supported
                }),
                mcp_capabilities: None,
            }),
            cwd: None,
            mcp_servers: None,
            unstable: None,
            models: None,
            real_time: None,
        };

        // This should fail - image content in user input without image capability
        let scenario_with_image = Scenario {
            participants: Vec::new(),
            name: "image_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(extended_config.clone()),
            timeline: vec![TimelineEvent::UserInputs {
                user_inputs: vec![UserInputEntry {
                    as_actor: None,
                    relative_time: 100,
                    input: InputContent::Rich(vec![RichContentBlock::Image {
                        mime_type: "image/png".to_string(),
                        path: None,
                        data: Some("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".to_string()),
                    }]),
                    target: None,
                    meta: None,
                    expected_response: None,
                }],
            }.into()],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_with_image.validate_acp_requirements().is_err());

        // This should pass - audio content in user input with audio capability
        let scenario_with_audio = Scenario {
            participants: Vec::new(),
            name: "audio_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(extended_config),
            timeline: vec![TimelineEvent::UserInputs {
                user_inputs: vec![UserInputEntry {
                    as_actor: None,
                    relative_time: 100,
                    input: InputContent::Rich(vec![RichContentBlock::Audio {
                        mime_type: "audio/wav".to_string(),
                        path: None,
                        data: Some("UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAABfAAfAK4BEAGAAQACABkYXRhAgAAAAEA=".to_string()),
                    }]),
                    target: None,
                    meta: None,
                    expected_response: None,
                }],
            }.into()],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_with_audio.validate_acp_requirements().is_ok());
    }

    /// Verifies MCP server transport requires matching capability (HTTP/SSE).
    #[test]
    fn validate_mcp_server_transport_alignment() {
        use model::{AcpCapabilities, AcpConfig, AcpMcpCapabilities, McpServerConfig};

        // Test SSE deprecation warning (validation passes but warning printed)
        let sse_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: None,
                prompt_capabilities: None,
                mcp_capabilities: Some(AcpMcpCapabilities {
                    http: Some(true),
                    sse: Some(true), // This should trigger warning
                }),
            }),
            cwd: None,
            mcp_servers: Some(vec![McpServerConfig {
                name: "test_server".to_string(),
                command: Some("/usr/bin/server".to_string()),
                args: None,
                env: None,
            }]),
            unstable: None,
            models: None,
            real_time: None,
        };

        let scenario = Scenario {
            participants: Vec::new(),
            name: "sse_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(sse_config),
            timeline: vec![],
            rules: None,
            fleet: None,
            expect: None,
        };

        // Should validate successfully but print warning
        assert!(scenario.validate_acp_requirements().is_ok());

        // Test HTTP transport capability validation
        let http_only_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: None,
                prompt_capabilities: None,
                mcp_capabilities: Some(AcpMcpCapabilities {
                    http: Some(false), // HTTP not supported
                    sse: Some(false),
                }),
            }),
            cwd: None,
            mcp_servers: Some(vec![McpServerConfig {
                name: "http_server".to_string(),
                command: None, // No command = assumes HTTP/SSE transport
                args: None,
                env: None,
            }]),
            unstable: None,
            models: None,
            real_time: None,
        };

        let scenario_no_http = Scenario {
            participants: Vec::new(),
            name: "http_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(http_only_config),
            timeline: vec![],
            rules: None,
            fleet: None,
            expect: None,
        };

        // Should fail - server needs HTTP/SSE transport but neither is enabled
        assert!(scenario_no_http.validate_acp_requirements().is_err());
    }

    /// Verifies loadSession capability must align with sessionStart boundary presence.
    #[test]
    fn load_session_requires_boundary_and_capability_alignment() {
        use model::{AcpCapabilities, AcpConfig, SessionStartData, TimelineEvent};

        // loadSession enabled but no boundary -> fail
        let scenario_missing_boundary = Scenario {
            participants: Vec::new(),
            name: "missing_boundary".into(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(AcpConfig {
                capabilities: Some(AcpCapabilities {
                    load_session: Some(true),
                    prompt_capabilities: None,
                    mcp_capabilities: None,
                }),
                cwd: None,
                mcp_servers: None,
                unstable: None,
                models: None,
                real_time: None,
            }),
            timeline: vec![],
            rules: None,
            fleet: None,
            expect: None,
        };
        assert!(scenario_missing_boundary.validate_acp_requirements().is_err());

        // boundary present but capability disabled -> fail
        let scenario_missing_capability = Scenario {
            participants: Vec::new(),
            name: "missing_capability".into(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(AcpConfig {
                capabilities: Some(AcpCapabilities {
                    load_session: Some(false),
                    prompt_capabilities: None,
                    mcp_capabilities: None,
                }),
                cwd: None,
                mcp_servers: None,
                unstable: None,
                models: None,
                real_time: None,
            }),
            timeline: vec![
                TimelineEvent::SessionStart {
                    meta: None,
                    session_start: SessionStartData {
                        session_id: None,
                        expected_prompt_response: None,
                    },
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };
        assert!(scenario_missing_capability.validate_acp_requirements().is_err());

        // capability enabled and boundary present -> ok
        let scenario_aligned = Scenario {
            participants: Vec::new(),
            name: "aligned".into(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(AcpConfig {
                capabilities: Some(AcpCapabilities {
                    load_session: Some(true),
                    prompt_capabilities: None,
                    mcp_capabilities: None,
                }),
                cwd: None,
                mcp_servers: None,
                unstable: None,
                models: None,
                real_time: None,
            }),
            timeline: vec![
                TimelineEvent::SessionStart {
                    meta: None,
                    session_start: SessionStartData {
                        session_id: Some("sess-1".into()),
                        expected_prompt_response: None,
                    },
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };
        assert!(scenario_aligned.validate_acp_requirements().is_ok());
    }

    /// Verifies content block validation for edge cases like empty text and invalid base64.
    #[test]
    fn validate_content_block_edge_cases() {
        use model::{ContentAnnotation, RichContentBlock};
        let temp_dir = tempdir().expect("tempdir");
        let img_path = temp_dir.path().join("image.jpg");
        fs::write(&img_path, "fake").expect("write image");

        // Test empty text validation
        let empty_text = RichContentBlock::Text {
            text: "".to_string(),
            annotations: None,
        };
        assert!(validation::validate_rich_content_block(&empty_text, None).is_err());

        // Test invalid MIME types
        let invalid_image = RichContentBlock::Image {
            mime_type: "invalid/mime".to_string(),
            path: None,
            data: Some("data".to_string()),
        };
        assert!(validation::validate_rich_content_block(&invalid_image, None).is_err());

        let invalid_audio = RichContentBlock::Audio {
            mime_type: "invalid/audio".to_string(),
            path: None,
            data: Some("data".to_string()),
        };
        assert!(validation::validate_rich_content_block(&invalid_audio, None).is_err());

        // Test invalid base64
        let invalid_base64 = RichContentBlock::Image {
            mime_type: "image/png".to_string(),
            path: None,
            data: Some("invalid@base64!".to_string()),
        };
        assert!(validation::validate_rich_content_block(&invalid_base64, None).is_err());

        // Test invalid annotations
        let invalid_priority = RichContentBlock::Text {
            text: "test".to_string(),
            annotations: Some(vec![ContentAnnotation {
                priority: Some(1.5), // Invalid - should be 0.0-1.0
                audience: None,
                metadata: None,
            }]),
        };
        assert!(validation::validate_rich_content_block(&invalid_priority, None).is_err());

        // Test valid cases
        let valid_image = RichContentBlock::Image {
            mime_type: "image/jpeg".to_string(),
            path: Some("image.jpg".to_string()),
            data: None, // Path-based, no data needed
        };
        assert!(
            validation::validate_rich_content_block(&valid_image, Some(temp_dir.path())).is_ok()
        );

        let valid_resource = RichContentBlock::Resource {
            resource: model::EmbeddedResource {
                uri: "file:///workspace/file.py".to_string(),
                mime_type: "text/x-python".to_string(),
                text: Some("print('hello')".to_string()),
            },
        };
        assert!(validation::validate_rich_content_block(&valid_resource, None).is_ok());
    }

    /// Verifies full scenario validation enforces ACP capability constraints.
    #[test]
    fn validate_scenario_acp_integration() {
        use model::{AcpCapabilities, AcpConfig, AcpPromptCapabilities, RichContentBlock};

        // Test scenario with ACP config validates content properly
        let acp_config = AcpConfig {
            capabilities: Some(AcpCapabilities {
                load_session: None,
                prompt_capabilities: Some(AcpPromptCapabilities {
                    image: Some(true),
                    audio: Some(false),
                    embedded_context: Some(true),
                }),
                mcp_capabilities: None,
            }),
            cwd: None,
            mcp_servers: None,
            unstable: Some(true),
            models: None,
            real_time: None,
        };

        // Valid scenario with supported content types in user input
        let valid_scenario = Scenario {
            participants: Vec::new(),
            name: "integration_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(acp_config.clone()),
            timeline: vec![
                TimelineEvent::UserInputs {
                    user_inputs: vec![UserInputEntry {
                        as_actor: None,
                        relative_time: 100,
                        input: InputContent::Rich(vec![RichContentBlock::Image {
                            mime_type: "image/png".to_string(),
                            path: None,
                            data: Some("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".to_string()),
                        }]),
                        target: None,
                        meta: None,
                        expected_response: None,
                    }],
                }.into(),
                TimelineEvent::SetModel {
        meta: None,
                    set_model: model::SetModelData {
                        model_id: "claude-3-sonnet".to_string(),
                    },
                }.into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(valid_scenario.validate_acp_requirements().is_ok());

        // Invalid scenario - uses unsupported audio content in user input
        let invalid_scenario = Scenario {
            participants: Vec::new(),
            name: "invalid_integration_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(acp_config),
            timeline: vec![TimelineEvent::UserInputs {
                user_inputs: vec![UserInputEntry {
                    as_actor: None,
                    relative_time: 100,
                    input: InputContent::Rich(vec![RichContentBlock::Audio {
                        mime_type: "audio/wav".to_string(),
                        path: None,
                        data: Some("UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAABfAAfAK4BEAGAAQACABkYXRhAgAAAAEA=".to_string()),
                    }]),
                    target: None,
                    meta: None,
                    expected_response: None,
                }],
            }.into()],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(invalid_scenario.validate_acp_requirements().is_err());
    }

    /// Verifies assistant response content requires matching prompt capabilities.
    #[test]
    fn validate_assistant_content_capabilities() {
        use model::{
            AcpCapabilities, AcpConfig, AcpPromptCapabilities, AssistantStep, ContentBlock,
            RichContentBlock, TimelineEvent,
        };

        let image_block = RichContentBlock::Image {
            mime_type: "image/png".to_string(),
            path: None,
            data: Some("Zg==".to_string()), // base64 for "f"
        };

        let scenario_without_image_cap = Scenario {
            participants: Vec::new(),
            name: "assistant_capabilities_fail".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(AcpConfig {
                capabilities: Some(AcpCapabilities {
                    load_session: None,
                    prompt_capabilities: Some(AcpPromptCapabilities {
                        image: Some(false),
                        audio: None,
                        embedded_context: None,
                    }),
                    mcp_capabilities: None,
                }),
                cwd: None,
                mcp_servers: None,
                unstable: None,
                models: None,
                real_time: None,
            }),
            timeline: vec![
                TimelineEvent::LlmResponse {
                    meta: None,
                    llm_response: vec![ResponseElement::Assistant {
                        assistant: vec![AssistantStep {
                            relative_time: 0,
                            content: ContentBlock::Rich(image_block.clone()),
                        }],
                    }],
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        assert!(scenario_without_image_cap.validate_acp_requirements().is_err());

        let scenario_with_image_cap = Scenario {
            participants: Vec::new(),
            timeline: vec![
                TimelineEvent::LlmResponse {
                    meta: None,
                    llm_response: vec![ResponseElement::Assistant {
                        assistant: vec![AssistantStep {
                            relative_time: 0,
                            content: ContentBlock::Rich(image_block),
                        }],
                    }],
                }
                .into(),
            ],
            ..scenario_without_image_cap.clone()
        };

        let mut acp = scenario_with_image_cap.acp.clone().unwrap();
        if let Some(caps) = &mut acp.capabilities {
            caps.prompt_capabilities = Some(AcpPromptCapabilities {
                image: Some(true),
                audio: None,
                embedded_context: None,
            });
        }
        let mut scenario_with_image_cap = scenario_with_image_cap;
        scenario_with_image_cap.acp = Some(acp);

        assert!(scenario_with_image_cap.validate_acp_requirements().is_ok());
    }

    /// Verifies partition_by_session_start separates historical and live events.
    #[test]
    fn partition_by_session_start_splits_timeline() {
        use serde_yaml::Value;

        let scenario = Scenario {
            participants: Vec::new(),
            name: "partition".into(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: Some(model::AcpConfig {
                capabilities: Some(model::AcpCapabilities {
                    load_session: Some(true),
                    prompt_capabilities: None,
                    mcp_capabilities: None,
                }),
                cwd: None,
                mcp_servers: None,
                unstable: None,
                models: None,
                real_time: None,
            }),
            timeline: vec![
                TimelineEvent::Status {
                    status: "before".into(),
                }
                .into(),
                TimelineEvent::SessionStart {
                    meta: Some(Value::String("meta".into())),
                    session_start: model::SessionStartData {
                        session_id: Some("sess".into()),
                        expected_prompt_response: None,
                    },
                }
                .into(),
                TimelineEvent::Status {
                    status: "after".into(),
                }
                .into(),
            ],
            rules: None,
            fleet: None,
            expect: None,
        };

        let partitioned = scenario.partition_by_session_start();
        assert_eq!(partitioned.historical.len(), 1);
        assert_eq!(partitioned.live.len(), 1);
        assert!(partitioned.session_start.is_some());
        assert!(partitioned.session_start_meta.is_some());
    }

    /// Verifies default rules merge config into scenario during resolution.
    #[test]
    fn rules_are_resolved_with_defaults() {
        use model::{Scenario, SymbolTable};
        let yaml = r#"
name: rules_test
rules:
  - default: true
    config:
      server:
        mode: "mock"
      tags: ["base"]
timeline: []
"#;
        let symbols = SymbolTable::new();
        let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        let resolved = crate::loader::resolve_rules_recursive(value, &symbols).unwrap();
        let scenario: Scenario = serde_yaml::from_value(resolved).unwrap();
        assert_eq!(
            scenario.server.as_ref().and_then(|s| s.mode.clone()),
            Some("mock".into())
        );
        assert!(scenario.tags.contains(&"base".to_string()));
    }

    /// Verifies rules with undefined symbols skip without error.
    #[test]
    fn undefined_symbol_rules_do_not_error() {
        use model::{Scenario, SymbolTable};
        let yaml = r#"
name: rules_undefined
rules:
  - when: "$missing_flag"
    config:
      server:
        mode: "mock"
  - default: true
    config:
      server:
        mode: "none"
timeline: []
"#;
        let symbols = SymbolTable::new();
        let value: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        let resolved = crate::loader::resolve_rules_recursive(value, &symbols).unwrap();
        let scenario: Scenario = serde_yaml::from_value(resolved).unwrap();
        assert_eq!(scenario.server.unwrap().mode, Some("none".into()));
    }

    /// Verifies symbol-based rule conditions control config merging.
    #[test]
    fn rule_symbols_control_merging() {
        use model::{Scenario, SymbolTable, SymbolValue};
        let yaml = r#"
name: symbol_rules
rules:
  - when: "$env == \"prod\""
    config:
      server:
        mode: "mock"
  - default: true
    config:
      server:
        mode: "none"
timeline: []
"#;
        let mut symbols = SymbolTable::new();
        symbols.define("env".into(), SymbolValue::String("prod".into()));
        let raw: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        let resolved = crate::loader::resolve_rules_recursive(raw, &symbols).unwrap();
        let scenario: Scenario = serde_yaml::from_value(resolved).unwrap();
        assert_eq!(scenario.server.unwrap().mode, Some("mock".into()));
    }

    /// Verifies timeline event meta fields must be YAML mappings.
    #[test]
    fn meta_validation_rejects_non_mapping() {
        use model::{AgentFileReadsData, FileReadSpec, TimelineEvent};

        let scenario = Scenario {
            participants: Vec::new(),
            name: "meta_test".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            fleet: None,
            timeline: vec![
                TimelineEvent::AgentFileReads {
                    agent_file_reads: AgentFileReadsData {
                        files: vec![FileReadSpec {
                            path: "/tmp/test".to_string(),
                            expected_content: None,
                        }],
                    },
                    meta: Some(serde_yaml::Value::String("not a map".into())),
                }
                .into(),
            ],
            expect: None,
        };

        assert!(scenario.validate_acp_requirements().is_err());
    }

    /// Verifies legacy 'events' key is rejected with a helpful error message.
    #[test]
    fn legacy_events_key_is_rejected() {
        let yaml = r#"
name: legacy
events:
  - think: "old"
"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.yaml");
        std::fs::write(&path, yaml).unwrap();

        let err = Scenario::from_file_with_symbols(&path, &model::SymbolTable::new())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("legacy"),
            "expected legacy rejection, got {err}"
        );
    }

    /// Verifies RichContentBlock parsing with camelCase YAML field names.
    #[test]
    fn parse_rich_content_block_from_yaml() {
        use model::RichContentBlock;
        // Test parsing rich content blocks (image, audio) from YAML.
        // Verifies that `#[serde(rename = "mimeType")]` attributes correctly map
        // camelCase YAML field names to snake_case Rust field names.
        let yaml = r#"
type: image
data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/wIAAgMBApT9swAAAABJRU5ErkJggg=='
mimeType: image/png
"#;
        let block: RichContentBlock =
            serde_yaml::from_str(yaml).expect("Failed to parse rich content block");
        match block {
            RichContentBlock::Image {
                mime_type, data, ..
            } => {
                assert_eq!(mime_type, "image/png");
                assert!(data.is_some());
            }
            _ => panic!("Expected Image variant"),
        }

        // Also verify audio variant
        let yaml_audio = r#"
type: audio
data: 'UklGRigAAABXQVZFZm10IBAAAAABAAEAESsAACJWAAACABAAZGF0YQAAAAA='
mimeType: audio/wav
"#;
        let block_audio: RichContentBlock =
            serde_yaml::from_str(yaml_audio).expect("Failed to parse audio content block");
        match block_audio {
            RichContentBlock::Audio {
                mime_type, data, ..
            } => {
                assert_eq!(mime_type, "audio/wav");
                assert!(data.is_some());
            }
            _ => panic!("Expected Audio variant"),
        }
    }

    /// Verifies InputContent::Rich parses arrays of mixed content blocks.
    #[test]
    fn parse_rich_input_content_from_yaml() {
        use model::InputContent;
        // Test parsing InputContent::Rich from YAML with multiple content blocks
        let yaml = r#"
- type: text
  text: 'Describe the image'
- type: image
  data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/wIAAgMBApT9swAAAABJRU5ErkJggg=='
  mimeType: image/png
"#;
        let content: InputContent =
            serde_yaml::from_str(yaml).expect("Failed to parse input content");
        match content {
            InputContent::Rich(blocks) => {
                assert_eq!(blocks.len(), 2);
            }
            _ => panic!("Expected Rich variant"),
        }
    }

    // ---- M26: Role Tags & Channel Events tests ----

    /// Verifies that a multi-role scenario YAML with role-tagged events parses correctly.
    #[test]
    fn test_multi_role_scenario_parse() {
        let yaml = r#"
name: multi-role-e2e
server:
  llmApiStyle: anthropic
  roles:
    manager:
      llmApiStyle: anthropic
      matchHeader:
        name: X-AH-E2E-Role
        value: manager
    implementation:
      llmApiStyle: openai
      matchHeader:
        name: X-AH-E2E-Role
        value: implementation
fleet:
  shape:
    claude:
      min: 1
      max: 3
    opencode:
      min: 1
      max: 1
  mode: local
  workspaceFixture: basic-repo
timeline:
  - role: manager
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "I'll delegate this task"
  - channelInbound:
      channel: slack
      content: "New task assigned"
      sender: user-1
      threadId: thread-123
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 200
            content: "Working on the implementation"
  - presenceChange:
      activeChannel: telegram
  - role: manager
    agentToolUse:
      toolName: listTasks
      args: {}
      result: "2 tasks pending"
      status: ok
  - assert:
      text:
        contains:
          - "delegate"
      channelOutbound:
        channel: slack
        contentContains: "status update"
  - complete: true
"#;
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse multi-role scenario");
        assert_eq!(scenario.name, "multi-role-e2e");

        // Verify server.roles parsed
        let server = scenario.server.as_ref().expect("server config");
        let roles = server.roles.as_ref().expect("roles config");
        assert_eq!(roles.len(), 2);
        assert!(roles.contains_key("manager"));
        assert!(roles.contains_key("implementation"));
        let manager_role = &roles["manager"];
        assert_eq!(manager_role.llm_api_style.as_deref(), Some("anthropic"));
        let mh = manager_role.match_header.as_ref().expect("matchHeader");
        assert_eq!(mh.name, "X-AH-E2E-Role");
        assert_eq!(mh.value, "manager");
        let impl_role = &roles["implementation"];
        assert_eq!(impl_role.llm_api_style.as_deref(), Some("openai"));

        // Verify fleet config parsed
        let fleet = scenario.fleet.as_ref().expect("fleet config");
        assert_eq!(fleet.shape.len(), 2);
        assert_eq!(fleet.shape["claude"].min, 1);
        assert_eq!(fleet.shape["claude"].max, 3);
        assert_eq!(fleet.mode.as_deref(), Some("local"));
        assert_eq!(fleet.workspace_fixture.as_deref(), Some("basic-repo"));

        // Verify timeline events and role tags
        assert_eq!(scenario.timeline.len(), 7);

        // Event 0: role=manager llmResponse
        assert_eq!(scenario.timeline[0].role.as_deref(), Some("manager"));
        assert!(matches!(
            &scenario.timeline[0].event,
            TimelineEvent::LlmResponse { .. }
        ));

        // Event 1: channelInbound (no role)
        assert!(scenario.timeline[1].role.is_none());
        match &scenario.timeline[1].event {
            TimelineEvent::ChannelInbound { channel_inbound } => {
                assert_eq!(channel_inbound.channel, "slack");
                assert_eq!(channel_inbound.content, "New task assigned");
                assert_eq!(channel_inbound.sender.as_deref(), Some("user-1"));
                assert_eq!(channel_inbound.thread_id.as_deref(), Some("thread-123"));
            }
            other => panic!("Expected ChannelInbound, got {:?}", other),
        }

        // Event 2: role=implementation llmResponse
        assert_eq!(scenario.timeline[2].role.as_deref(), Some("implementation"));
        assert!(matches!(
            &scenario.timeline[2].event,
            TimelineEvent::LlmResponse { .. }
        ));

        // Event 3: presenceChange (no role)
        assert!(scenario.timeline[3].role.is_none());
        match &scenario.timeline[3].event {
            TimelineEvent::PresenceChange { presence_change } => {
                assert_eq!(presence_change.active_channel, "telegram");
            }
            other => panic!("Expected PresenceChange, got {:?}", other),
        }

        // Event 4: role=manager agentToolUse
        assert_eq!(scenario.timeline[4].role.as_deref(), Some("manager"));
        assert!(matches!(
            &scenario.timeline[4].event,
            TimelineEvent::AgentToolUse { .. }
        ));

        // Event 5: assert with channelOutbound
        assert!(scenario.timeline[5].role.is_none());
        match &scenario.timeline[5].event {
            TimelineEvent::Assert { assert } => {
                let co = assert.channel_outbound.as_ref().expect("channelOutbound assertion");
                assert_eq!(co.channel, "slack");
                assert_eq!(co.content_contains.as_deref(), Some("status update"));
            }
            other => panic!("Expected Assert, got {:?}", other),
        }

        // Event 6: complete
        assert!(matches!(
            &scenario.timeline[6].event,
            TimelineEvent::Complete { .. }
        ));
    }

    /// Verifies that existing single-role scenarios still load unchanged (backwards compat).
    #[test]
    fn test_single_role_scenario_backwards_compat() {
        // Re-use the existing SAMPLE constant which has no role fields
        let scenario: Scenario = serde_yaml::from_str(SAMPLE).expect("parse single-role scenario");
        assert_eq!(scenario.name, "demo");
        assert_eq!(scenario.timeline.len(), 5);

        // All events should have role = None
        for tagged in &scenario.timeline {
            assert!(
                tagged.role.is_none(),
                "Expected no role for single-role scenario, but got {:?}",
                tagged.role
            );
        }

        // Verify events parse correctly
        assert!(matches!(
            &scenario.timeline[0].event,
            TimelineEvent::LlmResponse { .. }
        ));
        assert!(matches!(
            &scenario.timeline[1].event,
            TimelineEvent::AgentToolUse { .. }
        ));
        assert!(matches!(
            &scenario.timeline[2].event,
            TimelineEvent::AdvanceMs { .. }
        ));
        assert!(matches!(
            &scenario.timeline[3].event,
            TimelineEvent::LlmResponse { .. }
        ));
        assert!(matches!(
            &scenario.timeline[4].event,
            TimelineEvent::Complete { .. }
        ));

        // Verify the CONTROL scenario also loads
        let control: Scenario = serde_yaml::from_str(CONTROL).expect("parse control scenario");
        assert_eq!(control.timeline.len(), 6);
        for tagged in &control.timeline {
            assert!(tagged.role.is_none());
        }
    }

    /// Verifies ChannelInbound event parsing with minimal and full fields.
    #[test]
    fn test_channel_inbound_parsing() {
        let yaml = r#"
name: channel-test
timeline:
  - channelInbound:
      channel: slack
      content: "Hello"
  - channelInbound:
      channel: telegram
      content: "Full message"
      sender: bot-user
      threadId: t-456
"#;
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse channel scenario");
        assert_eq!(scenario.timeline.len(), 2);

        // Minimal channelInbound
        match &scenario.timeline[0].event {
            TimelineEvent::ChannelInbound { channel_inbound } => {
                assert_eq!(channel_inbound.channel, "slack");
                assert_eq!(channel_inbound.content, "Hello");
                assert!(channel_inbound.sender.is_none());
                assert!(channel_inbound.thread_id.is_none());
            }
            other => panic!("Expected ChannelInbound, got {:?}", other),
        }

        // Full channelInbound
        match &scenario.timeline[1].event {
            TimelineEvent::ChannelInbound { channel_inbound } => {
                assert_eq!(channel_inbound.channel, "telegram");
                assert_eq!(channel_inbound.content, "Full message");
                assert_eq!(channel_inbound.sender.as_deref(), Some("bot-user"));
                assert_eq!(channel_inbound.thread_id.as_deref(), Some("t-456"));
            }
            other => panic!("Expected ChannelInbound, got {:?}", other),
        }
    }

    /// Verifies PresenceChange event parsing.
    #[test]
    fn test_presence_change_parsing() {
        let yaml = r#"
name: presence-test
timeline:
  - presenceChange:
      activeChannel: telegram
"#;
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse presence scenario");
        assert_eq!(scenario.timeline.len(), 1);
        match &scenario.timeline[0].event {
            TimelineEvent::PresenceChange { presence_change } => {
                assert_eq!(presence_change.active_channel, "telegram");
            }
            other => panic!("Expected PresenceChange, got {:?}", other),
        }
    }

    /// Verifies server.roles config parsing.
    #[test]
    fn test_server_roles_config() {
        let yaml = r#"
name: roles-config
server:
  llmApiStyle: anthropic
  roles:
    alpha:
      llmApiStyle: anthropic
      matchHeader:
        name: X-Role
        value: alpha
    beta:
      llmApiStyle: openai
timeline: []
"#;
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse roles config");
        let server = scenario.server.unwrap();
        let roles = server.roles.unwrap();
        assert_eq!(roles.len(), 2);
        assert_eq!(roles["alpha"].llm_api_style.as_deref(), Some("anthropic"));
        assert_eq!(roles["beta"].llm_api_style.as_deref(), Some("openai"));
        let header = roles["alpha"].match_header.as_ref().unwrap();
        assert_eq!(header.name, "X-Role");
    }

    /// Verifies fleet config parsing.
    #[test]
    fn test_fleet_config() {
        let yaml = r#"
name: fleet-test
fleet:
  shape:
    worker:
      min: 2
      max: 5
  mode: docker
  workspaceFixture: monorepo
timeline: []
"#;
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse fleet config");
        let fleet = scenario.fleet.unwrap();
        assert_eq!(fleet.shape.len(), 1);
        assert_eq!(fleet.shape["worker"].min, 2);
        assert_eq!(fleet.shape["worker"].max, 5);
        assert_eq!(fleet.mode.as_deref(), Some("docker"));
        assert_eq!(fleet.workspace_fixture.as_deref(), Some("monorepo"));
    }

    /// An `error` step's `repeatForMs` (`specs/Scenario-Format.md`) is read
    /// from the scenario and written back under the same name; a step
    /// without it has none.
    #[test]
    fn error_repeat_for_ms_round_trips() {
        let yaml = r#"
name: overloaded-until
timeline:
  - llmResponse:
      - error:
          errorType: server_error
          statusCode: 503
          message: "at capacity"
          repeatForMs: 2500
  - llmResponse:
      - error:
          errorType: server_error
          message: "once"
"#;
        use model::{ResponseElement, TimelineEvent};
        let scenario: Scenario = serde_yaml::from_str(yaml).expect("parse the scenario");
        let errors: Vec<serde_json::Value> = scenario
            .timeline
            .iter()
            .filter_map(|tagged| match &tagged.event {
                TimelineEvent::LlmResponse { llm_response, .. } => llm_response.first(),
                _ => None,
            })
            .filter_map(|element| match element {
                ResponseElement::Error { error } => Some(error),
                _ => None,
            })
            .map(|error| serde_json::to_value(error).expect("serialize the error"))
            .collect();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0]["repeatForMs"], 2500, "{errors:?}");
        assert!(
            errors[1]["repeatForMs"].is_null(),
            "no repeat unless asked: {errors:?}"
        );
    }
}
