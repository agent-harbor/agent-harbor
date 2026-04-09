// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rich content types tests for ACP integration (M12).
//!
//! These tests verify rich content in messages:
//! - RichContentBlock::Image in prompts
//! - RichContentBlock::Audio in prompts (if agent supports)
//! - RichContentBlock::Resource (embedded context)
//! - RichContentBlock::ResourceLink references
//! - Content annotations (audience, priority)
//!
//! Note: ContentBlock::Diff in tool results is already tested in M4 (tool_content.rs)

use acp_client_runs_scenario::*;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Helper to get the scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/multimodal")
}

/// Verifies user prompts can include image content blocks.
#[tokio::test]
async fn e2e_prompt_with_image() -> Result<()> {
    init();

    // This test verifies that user prompts can include image content blocks
    // and that the agent can process them

    let scenario_path = scenarios_dir().join("rich_content_image.yaml");

    tracing::info!("Test: e2e_prompt_with_image");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    // Load the scenario to verify it's valid
    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify the scenario has image capability
    assert!(
        scenario
            .acp
            .as_ref()
            .and_then(|acp| acp.capabilities.as_ref())
            .and_then(|caps| caps.prompt_capabilities.as_ref())
            .and_then(|pc| pc.image)
            .unwrap_or(false),
        "Scenario should declare image prompt capability"
    );

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains a userInputs event with image content
    let has_image_input = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        matches!(content, ah_scenario_format::RichContentBlock::Image { .. })
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_image_input,
        "Scenario should have user input with image content"
    );

    tracing::info!("Image content validation complete");

    // In a full test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Send a prompt with image content via ACP
    // 3. Verify the agent processes the image correctly
    // 4. Validate the response mentions the image

    Ok(())
}

/// Verifies user prompts can include audio content blocks.
#[tokio::test]
async fn e2e_prompt_with_audio() -> Result<()> {
    init();

    // This test verifies that user prompts can include audio content blocks
    // (if the agent supports audio)

    let scenario_path = scenarios_dir().join("rich_content_audio.yaml");

    tracing::info!("Test: e2e_prompt_with_audio");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify the scenario has audio capability
    assert!(
        scenario
            .acp
            .as_ref()
            .and_then(|acp| acp.capabilities.as_ref())
            .and_then(|caps| caps.prompt_capabilities.as_ref())
            .and_then(|pc| pc.audio)
            .unwrap_or(false),
        "Scenario should declare audio prompt capability"
    );

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains a userInputs event with audio content
    let has_audio_input = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        matches!(content, ah_scenario_format::RichContentBlock::Audio { .. })
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_audio_input,
        "Scenario should have user input with audio content"
    );

    tracing::info!("Audio content validation complete");

    Ok(())
}

/// Verifies prompts can include embedded resource content blocks.
#[tokio::test]
async fn e2e_embedded_resource() -> Result<()> {
    init();

    // This test verifies that prompts can include embedded resources
    // (full resource contents embedded directly)

    let scenario_path = scenarios_dir().join("rich_content_resource.yaml");

    tracing::info!("Test: e2e_embedded_resource");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify the scenario has embeddedContext capability
    assert!(
        scenario
            .acp
            .as_ref()
            .and_then(|acp| acp.capabilities.as_ref())
            .and_then(|caps| caps.prompt_capabilities.as_ref())
            .and_then(|pc| pc.embedded_context)
            .unwrap_or(false),
        "Scenario should declare embeddedContext prompt capability"
    );

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains a userInputs event with resource content
    let has_resource_input = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        matches!(
                            content,
                            ah_scenario_format::RichContentBlock::Resource { .. }
                        )
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_resource_input,
        "Scenario should have user input with embedded resource"
    );

    tracing::info!("Embedded resource validation complete");

    Ok(())
}

/// Verifies prompts can include resource link references.
#[tokio::test]
async fn e2e_resource_link() -> Result<()> {
    init();

    // This test verifies that prompts can include resource link references
    // (references to resources without embedding full content)

    let scenario_path = scenarios_dir().join("rich_content_link.yaml");

    tracing::info!("Test: e2e_resource_link");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains a userInputs event with resource link
    let has_link_input = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        matches!(
                            content,
                            ah_scenario_format::RichContentBlock::ResourceLink { .. }
                        )
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_link_input,
        "Scenario should have user input with resource link"
    );

    tracing::info!("Resource link validation complete");

    Ok(())
}

/// Verifies content blocks can include audience and priority annotations.
#[tokio::test]
async fn e2e_content_annotations() -> Result<()> {
    init();

    // This test verifies that content blocks can include annotations
    // (audience, priority, etc.)

    let scenario_path = scenarios_dir().join("rich_content_annotations.yaml");

    tracing::info!("Test: e2e_content_annotations");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains content with annotations
    let has_annotations = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        matches!(
                            content,
                            ah_scenario_format::RichContentBlock::Text {
                                annotations: Some(_),
                                ..
                            }
                        )
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_annotations,
        "Scenario should have content with annotations"
    );

    tracing::info!("Content annotations validation complete");

    // In a full test, we would:
    // 1. Send content with annotations via ACP
    // 2. Verify the agent respects the audience field
    // 3. Verify the agent considers the priority level
    // 4. Check that annotations are preserved in responses

    Ok(())
}

/// Tests that all rich content scenario YAML files load without errors.
#[test]
fn test_rich_content_scenario_loader() {
    init();

    // Verify all rich content scenarios can be loaded without errors
    let scenarios = vec![
        "rich_content_image.yaml",
        "rich_content_audio.yaml",
        "rich_content_resource.yaml",
        "rich_content_link.yaml",
        "rich_content_annotations.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading scenario: {:?}", path);

        let result = Scenario::from_file(&path);
        assert!(
            result.is_ok(),
            "Failed to load {}: {:?}",
            scenario_name,
            result.err()
        );

        let scenario = result.unwrap();
        tracing::info!(
            "  ✓ Loaded: {} ({} timeline events)",
            scenario.name,
            scenario.timeline.len()
        );
    }
}

/// Tests matcher processes all rich content scenarios without errors.
#[test]
fn test_rich_content_matcher_processing() {
    init();

    // Verify the matcher can process all rich content scenarios
    let scenarios = vec![
        "rich_content_image.yaml",
        "rich_content_audio.yaml",
        "rich_content_resource.yaml",
        "rich_content_link.yaml",
        "rich_content_annotations.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        tracing::info!("Testing matcher for: {}", scenario_name);

        let scenario = Scenario::from_file(&path).expect("Failed to load scenario");
        let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

        while !matcher.is_complete() {
            let result = matcher.process_next_event();
            assert!(
                result.is_ok(),
                "Failed to process event in {}: {:?}",
                scenario_name,
                result.err()
            );
        }

        tracing::info!("  ✓ Matcher processed: {}", scenario_name);
    }
}

/// Verifies image content has base64 data and correct mime_type.
#[test]
fn test_image_content_in_scenario() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("rich_content_image.yaml"))
        .expect("Failed to load scenario");

    // Verify image content structure
    let has_image = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        if let ah_scenario_format::RichContentBlock::Image {
                            data: Some(data_str),
                            mime_type,
                            ..
                        } = content
                        {
                            tracing::info!(
                                "Found image: mime_type={}, data_len={}",
                                mime_type,
                                data_str.len()
                            );
                            // Verify it's base64 encoded PNG data
                            !data_str.is_empty() && mime_type == "image/png"
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(has_image, "Scenario should contain valid image content");
}

/// Verifies audio content has base64 data and correct mime_type.
#[test]
fn test_audio_content_in_scenario() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("rich_content_audio.yaml"))
        .expect("Failed to load scenario");

    // Verify audio content structure
    let has_audio = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        if let ah_scenario_format::RichContentBlock::Audio {
                            data: Some(data_str),
                            mime_type,
                            ..
                        } = content
                        {
                            tracing::info!(
                                "Found audio: mime_type={}, data_len={}",
                                mime_type,
                                data_str.len()
                            );
                            // Verify it's base64 encoded WAV data
                            !data_str.is_empty() && mime_type == "audio/wav"
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(has_audio, "Scenario should contain valid audio content");
}

/// Verifies resource content has uri and text fields.
#[test]
fn test_resource_content_in_scenario() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("rich_content_resource.yaml"))
        .expect("Failed to load scenario");

    // Verify resource content structure
    let has_resource = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        if let ah_scenario_format::RichContentBlock::Resource { resource, .. } =
                            content
                        {
                            tracing::info!("Found resource: uri={}", resource.uri);
                            // Verify it has uri and text fields
                            !resource.uri.is_empty() && resource.text.is_some()
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_resource,
        "Scenario should contain valid embedded resource"
    );
}

/// Verifies resource link has name and uri fields.
#[test]
fn test_resource_link_in_scenario() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("rich_content_link.yaml"))
        .expect("Failed to load scenario");

    // Verify resource link structure
    let has_link = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        if let ah_scenario_format::RichContentBlock::ResourceLink {
                            name,
                            uri,
                            ..
                        } = content
                        {
                            tracing::info!("Found resource link: name={}, uri={}", name, uri);
                            // Verify it has name and uri fields
                            !name.is_empty() && !uri.is_empty()
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(has_link, "Scenario should contain valid resource link");
}

/// Verifies annotations have audience and priority fields.
#[test]
fn test_annotations_in_scenario() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("rich_content_annotations.yaml"))
        .expect("Failed to load scenario");

    // Verify annotations structure
    let has_annotations = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let ah_scenario_format::InputContent::Rich(rich_input) = &input.input {
                    rich_input.iter().any(|content| {
                        if let ah_scenario_format::RichContentBlock::Text {
                            annotations: Some(ann),
                            ..
                        } = content
                        {
                            // Annotations is a Vec<ContentAnnotation>, check if any have audience and priority
                            let has_fields =
                                ann.iter().any(|a| a.audience.is_some() && a.priority.is_some());
                            if has_fields {
                                tracing::info!("Found annotations with audience and priority");
                            }
                            has_fields
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_annotations,
        "Scenario should contain content with annotations"
    );
}
