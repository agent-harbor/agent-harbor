// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stuck command scenario tests for anti-halting integration (M33).
//!
//! These tests verify the anti-halting system's ability to detect and handle
//! various types of stuck commands in end-to-end scenarios.
//!
//! # Scenario Types
//!
//! 1. **Interactive hangs**: stdin wait, password prompts, npm init
//! 2. **System-level hangs**: deadlocks, network timeouts, busy loops
//! 3. **I/O-related hangs**: FIFO blocking, resource exhaustion
//! 4. **Agent-level issues**: output floods, repeated failures (loops)
//!
//! # Testing Strategy
//!
//! Each test:
//! 1. Loads the scenario YAML file
//! 2. Verifies scenario structure (expected classification, feedback patterns)
//! 3. Validates anti-halting configuration is present
//! 4. Checks timeline events include proper tool execution simulation
//!
//! Note: These are structural validation tests. Full integration tests
//! that actually execute the stuck-binaries and trigger real anti-halting
//! detection require the complete E2E infrastructure to be wired up.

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

/// Helper to get the stuck-commands scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .expect("parent of manifest dir")
        .parent()
        .expect("tests parent")
        .parent()
        .expect("root parent")
        .join("tests/scenarios/stuck-commands")
}

/// Verifies a scenario file exists and can be loaded with valid structure.
fn verify_scenario_structure(scenario_name: &str) -> Result<Scenario> {
    let scenario_path = scenarios_dir().join(scenario_name);

    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Tags: {:?}", scenario.tags);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify basic structure
    assert!(
        !scenario.name.is_empty(),
        "Scenario name should not be empty"
    );
    assert!(
        !scenario.timeline.is_empty(),
        "Scenario timeline should not be empty"
    );
    assert!(
        scenario.tags.contains(&"stuck-commands".to_string()),
        "Scenario should have 'stuck-commands' tag"
    );
    assert!(
        scenario.tags.contains(&"anti-halting".to_string()),
        "Scenario should have 'anti-halting' tag"
    );

    Ok(scenario)
}

/// Verifies a scenario has the expected anti-halting tool execution events.
fn verify_anti_halting_events(scenario: &Scenario) {
    // Look for tool use events that simulate anti-halting feedback
    let has_tool_use = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    assert!(has_tool_use, "Scenario should have agentToolUse events");

    // Verify at least one tool execution has anti-halting marker in output
    let has_anti_halt_output = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event.content.as_ref().is_some_and(|c| c.contains("[AH-ANTI-HALT]"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_anti_halt_output,
        "Scenario should have [AH-ANTI-HALT] output marker"
    );
}

/// Verifies a scenario includes proper LLM response handling after anti-halt.
fn verify_recovery_response(scenario: &Scenario) {
    // Count LLM responses after tool use events
    let mut saw_tool_use = false;
    let mut saw_response_after_tool = false;

    for event in &scenario.timeline {
        match &event.event {
            ah_scenario_format::TimelineEvent::AgentToolUse { .. } => {
                saw_tool_use = true;
            }
            ah_scenario_format::TimelineEvent::LlmResponse { .. } if saw_tool_use => {
                saw_response_after_tool = true;
            }
            _ => {}
        }
    }

    assert!(
        saw_response_after_tool,
        "Scenario should have LLM response after tool use"
    );
}

// ============================================================================
// Interactive Hang Tests
// ============================================================================

/// Verifies the interactive_stdin scenario structure and content.
#[tokio::test]
async fn stuck_scenario_interactive_stdin() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_interactive_stdin");

    let scenario = verify_scenario_structure("interactive_stdin.yaml")?;

    // Verify interactive-specific tags
    assert!(
        scenario.tags.contains(&"interactive".to_string()),
        "Should have 'interactive' tag"
    );

    // Verify anti-halting events
    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify scenario includes stdin-specific content
    let has_stdin_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event.content.as_ref().is_some_and(|c| {
                        c.contains("Enter your name") || c.contains("waiting for input")
                    })
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_stdin_content, "Should have stdin-specific content");

    Ok(())
}

/// Verifies the interactive_password scenario structure and content.
#[tokio::test]
async fn stuck_scenario_interactive_password() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_interactive_password");

    let scenario = verify_scenario_structure("interactive_password.yaml")?;

    assert!(
        scenario.tags.contains(&"password".to_string()),
        "Should have 'password' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify password-specific content
    let has_password_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("Password") || c.contains("credential"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_password_content,
        "Should have password-specific content"
    );

    Ok(())
}

/// Verifies the interactive_npm_init scenario structure and content.
#[tokio::test]
async fn stuck_scenario_interactive_npm_init() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_interactive_npm_init");

    let scenario = verify_scenario_structure("interactive_npm_init.yaml")?;

    assert!(
        scenario.tags.contains(&"npm".to_string()),
        "Should have 'npm' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify npm-specific content and recommendation
    let has_npm_recommendation = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events
                    .iter()
                    .any(|event| event.content.as_ref().is_some_and(|c| c.contains("npm init -y")))
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_npm_recommendation,
        "Should recommend 'npm init -y' alternative"
    );

    Ok(())
}

// ============================================================================
// System-Level Hang Tests
// ============================================================================

/// Verifies the deadlock_mutex scenario structure and content.
#[tokio::test]
async fn stuck_scenario_deadlock_mutex() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_deadlock_mutex");

    let scenario = verify_scenario_structure("deadlock_mutex.yaml")?;

    assert!(
        scenario.tags.contains(&"deadlock".to_string()),
        "Should have 'deadlock' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify deadlock-specific content
    let has_deadlock_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("DeadlockOrContention") || c.contains("futex"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_deadlock_content,
        "Should have deadlock-specific content"
    );

    Ok(())
}

/// Verifies the network_timeout scenario structure and content.
#[tokio::test]
async fn stuck_scenario_network_timeout() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_network_timeout");

    let scenario = verify_scenario_structure("network_timeout.yaml")?;

    assert!(
        scenario.tags.contains(&"network".to_string()),
        "Should have 'network' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify network-specific content
    let has_network_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("Network") || c.contains("SYN_SENT"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_network_content, "Should have network-specific content");

    Ok(())
}

/// Verifies the busyloop scenario structure and content.
#[tokio::test]
async fn stuck_scenario_busyloop() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_busyloop");

    let scenario = verify_scenario_structure("busyloop.yaml")?;

    assert!(
        scenario.tags.contains(&"busyloop".to_string()),
        "Should have 'busyloop' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify busyloop-specific content
    let has_busyloop_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("BusyLoop") || c.contains("CPU usage"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_busyloop_content,
        "Should have busyloop-specific content"
    );

    Ok(())
}

// ============================================================================
// I/O-Related Hang Tests
// ============================================================================

/// Verifies the file_io_hang scenario structure and content.
#[tokio::test]
async fn stuck_scenario_file_io_hang() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_file_io_hang");

    let scenario = verify_scenario_structure("file_io_hang.yaml")?;

    assert!(
        scenario.tags.contains(&"fifo".to_string()),
        "Should have 'fifo' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify FIFO-specific content
    let has_fifo_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("FileIO") || c.contains("FIFO"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_fifo_content, "Should have FIFO-specific content");

    Ok(())
}

/// Verifies the resource_exhaustion scenario structure and content.
#[tokio::test]
async fn stuck_scenario_resource_exhaustion() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_resource_exhaustion");

    let scenario = verify_scenario_structure("resource_exhaustion.yaml")?;

    assert!(
        scenario.tags.contains(&"resource".to_string()),
        "Should have 'resource' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify resource-specific content
    let has_resource_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events
                    .iter()
                    .any(|event| event.content.as_ref().is_some_and(|c| c.contains("ResourceWait")))
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_resource_content,
        "Should have resource-specific content"
    );

    Ok(())
}

// ============================================================================
// Agent-Level Issue Tests
// ============================================================================

/// Verifies the output_flood scenario structure and content.
#[tokio::test]
async fn stuck_scenario_output_flood() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_output_flood");

    let scenario = verify_scenario_structure("output_flood.yaml")?;

    assert!(
        scenario.tags.contains(&"flood".to_string()),
        "Should have 'flood' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify output flood-specific content
    let has_flood_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("truncated") || c.contains("OUTPUT"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_flood_content,
        "Should have output flood-specific content"
    );

    Ok(())
}

/// Verifies the agent_loop scenario structure and content.
#[tokio::test]
async fn stuck_scenario_agent_loop() -> Result<()> {
    init();
    tracing::info!("Test: stuck_scenario_agent_loop");

    let scenario = verify_scenario_structure("agent_loop.yaml")?;

    assert!(
        scenario.tags.contains(&"loop-detection".to_string()),
        "Should have 'loop-detection' tag"
    );

    verify_anti_halting_events(&scenario);
    verify_recovery_response(&scenario);

    // Verify agent loop-specific content
    let has_loop_content = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event
                        .content
                        .as_ref()
                        .is_some_and(|c| c.contains("loop detected") || c.contains("repeated"))
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_loop_content, "Should have agent loop-specific content");

    // Verify multiple tool use events (simulating repeated failures)
    let tool_use_count = scenario
        .timeline
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                ah_scenario_format::TimelineEvent::AgentToolUse { .. }
            )
        })
        .count();

    assert!(
        tool_use_count >= 3,
        "Agent loop scenario should have at least 3 tool use events (repeated attempts)"
    );

    Ok(())
}

// ============================================================================
// All Scenarios Validation
// ============================================================================

/// Tests all stuck-command scenario YAML files can be loaded.
#[test]
fn test_all_stuck_command_scenarios_valid() {
    let scenarios = vec![
        "interactive_stdin.yaml",
        "interactive_password.yaml",
        "interactive_npm_init.yaml",
        "deadlock_mutex.yaml",
        "network_timeout.yaml",
        "busyloop.yaml",
        "file_io_hang.yaml",
        "resource_exhaustion.yaml",
        "output_flood.yaml",
        "agent_loop.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);

        let scenario = Scenario::from_file(&path)
            .unwrap_or_else(|e| panic!("Failed to load {}: {}", scenario_name, e));

        assert!(
            !scenario.timeline.is_empty(),
            "{} has empty timeline",
            scenario_name
        );

        assert!(
            scenario.tags.contains(&"stuck-commands".to_string()),
            "{} missing 'stuck-commands' tag",
            scenario_name
        );

        assert!(
            scenario.tags.contains(&"m33".to_string()),
            "{} missing 'm33' tag",
            scenario_name
        );

        tracing::info!(
            "Validated scenario: {} ({} timeline events)",
            scenario_name,
            scenario.timeline.len()
        );
    }
}

/// Tests stuck-binaries crate metadata.
#[test]
fn test_stuck_binaries_expected_classifications() {
    // Verify the stuck-binaries library exports expected data
    assert_eq!(stuck_binaries::STUCK_BINARY_NAMES.len(), 10);

    // Verify expected classifications are defined
    let classifications = [
        ("stuck_stdin", "Interactive"),
        ("stuck_password", "Interactive"),
        ("stuck_npm_init", "Interactive"),
        ("stuck_deadlock", "DeadlockOrContention"),
        ("stuck_network", "Network"),
        ("stuck_busyloop", "BusyLoop"),
        ("stuck_fifo", "FileIO"),
        ("stuck_resource", "ResourceWait"),
        ("stuck_output_flood", "BusyLoop"),
        ("stuck_agent_loop", "Unknown"),
    ];

    for (binary, expected) in classifications {
        let actual = stuck_binaries::expected_classification(binary);
        assert_eq!(
            actual, expected,
            "Expected {} for {}, got {}",
            expected, binary, actual
        );
    }
}

/// Tests stuck-binaries feedback patterns are defined.
#[test]
fn test_stuck_binaries_feedback_patterns() {
    for name in stuck_binaries::STUCK_BINARY_NAMES {
        let patterns = stuck_binaries::expected_feedback_patterns(name);

        assert!(
            !patterns.is_empty(),
            "Binary {} should have feedback patterns",
            name
        );

        // All should include the anti-halt marker
        assert!(
            patterns.contains(&"[AH-ANTI-HALT]"),
            "Binary {} feedback patterns should include [AH-ANTI-HALT]",
            name
        );
    }
}
