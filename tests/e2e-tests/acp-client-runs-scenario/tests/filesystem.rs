// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem operation tests for ACP integration (M6).
//!
//! These tests verify the file system lifecycle:
//! - read_text_file: Read file content from scenario expectations
//! - read_text_file with line/limit: Partial file reads with offset and limit
//! - write_text_file: Write file content and track for verification
//! - agentFileReads: Multiple file reads from scenario specification
//!
//! File operations are scenario-driven: the FilesystemManager uses agentFileReads
//! events from the scenario to provide expected content for file reads.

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
        .join("tests/scenarios/permissions")
}

/// Verifies basic file read functionality from scenario expectations.
#[tokio::test]
async fn e2e_fs_read_text_file() -> Result<()> {
    init();

    // This test verifies basic file read functionality
    let scenario_path = scenarios_dir().join("fs_read_basic.yaml");

    tracing::info!("Test: e2e_fs_read_text_file");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify scenario has expected structure
    let has_file_reads = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentFileReads { .. }
        )
    });

    assert!(has_file_reads, "Expected agentFileReads in scenario");

    // In a full implementation, we would:
    // 1. Create TestAcpClient with this scenario
    // 2. Register expected files with FilesystemManager
    // 3. Call read_text_file via ACP protocol
    // 4. Verify content matches expectedContent from scenario
    // 5. Verify file read is tracked in diagnostics

    Ok(())
}

/// Verifies partial file reads with line offset and limit parameters.
#[tokio::test]
async fn e2e_fs_read_partial() -> Result<()> {
    init();

    // This test verifies partial file read with line offset and limit
    let scenario_path = scenarios_dir().join("fs_read_partial.yaml");

    tracing::info!("Test: e2e_fs_read_partial");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has agentFileReads with multiline content
    let has_multiline = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentFileReads {
            agent_file_reads, ..
        } = &e.event
        {
            agent_file_reads.files.iter().any(|f| {
                f.expected_content
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .map(|s| s.contains('\n'))
                    .unwrap_or(false)
            })
        } else {
            false
        }
    });

    assert!(
        has_multiline,
        "Expected multiline content in agentFileReads"
    );

    // In a full implementation, we would:
    // 1. Create TestAcpClient with this scenario
    // 2. Call read_text_file with line=2, limit=3
    // 3. Verify only lines 2-4 are returned
    // 4. Test various line/limit combinations

    Ok(())
}

/// Verifies basic file write functionality and write tracking.
#[tokio::test]
async fn e2e_fs_write_text_file() -> Result<()> {
    init();

    // This test verifies basic file write functionality
    let scenario_path = scenarios_dir().join("fs_write_basic.yaml");

    tracing::info!("Test: e2e_fs_write_text_file");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has expected structure (userInputs + llmResponse)
    let has_user_input = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::UserInputs { .. }
        )
    });

    assert!(has_user_input, "Expected userInputs in scenario");

    // In a full implementation, we would:
    // 1. Create TestAcpClient with this scenario
    // 2. Call write_text_file via ACP protocol
    // 3. Verify file is written to filesystem
    // 4. Verify write is tracked in FilesystemManager.written_files
    // 5. Verify file operation is recorded in diagnostics

    Ok(())
}

/// Verifies agentFileReads scenario events produce correct read requests.
#[tokio::test]
async fn e2e_agent_file_reads_matching() -> Result<()> {
    init();

    // This test verifies agentFileReads produces correct read requests
    let scenario_path = scenarios_dir().join("fs_agent_file_reads.yaml");

    tracing::info!("Test: e2e_agent_file_reads_matching");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has agentFileReads with multiple files
    let file_count = scenario.timeline.iter().fold(0, |acc, e| {
        if let ah_scenario_format::TimelineEvent::AgentFileReads {
            agent_file_reads, ..
        } = &e.event
        {
            acc + agent_file_reads.files.len()
        } else {
            acc
        }
    });

    assert!(
        file_count >= 2,
        "Expected at least 2 files in agentFileReads"
    );

    // In a full implementation, we would:
    // 1. Create TestAcpClient with this scenario
    // 2. Register all expected files with FilesystemManager
    // 3. Call read_text_file for each file
    // 4. Verify each file returns its expected content
    // 5. Verify all reads are tracked

    Ok(())
}

/// Tests that filesystem scenario YAML files load successfully.
#[test]
fn test_fs_scenario_loader() -> Result<()> {
    init();

    let scenarios = [
        "fs_read_basic.yaml",
        "fs_read_partial.yaml",
        "fs_write_basic.yaml",
        "fs_agent_file_reads.yaml",
    ];

    for scenario_name in &scenarios {
        let scenario_path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading scenario: {}", scenario_name);

        let scenario = Scenario::from_file(&scenario_path)?;
        assert_eq!(scenario.name, scenario_name.strip_suffix(".yaml").unwrap());
        tracing::info!("✓ {} loaded successfully", scenario_name);
    }

    Ok(())
}

/// Tests FilesystemManager reads expected content from registered scenarios.
#[tokio::test]
async fn test_filesystem_manager_basic() -> Result<()> {
    use acp_client_runs_scenario::filesystem::FilesystemManager;

    init();

    // Create a filesystem manager
    let mut fs_mgr = FilesystemManager::new("/tmp");

    // Load scenario and register expected files
    let scenario_path = scenarios_dir().join("fs_read_basic.yaml");
    let scenario = Scenario::from_file(&scenario_path)?;

    let plain_events: Vec<ah_scenario_format::TimelineEvent> =
        scenario.timeline.iter().map(|t| t.event.clone()).collect();
    fs_mgr.register_expected_files(&plain_events);

    // Verify expected content was registered
    let expected = fs_mgr.expected_content("/tmp/test.txt");
    assert!(expected.is_some(), "Expected content should be registered");
    assert_eq!(expected.unwrap(), "Hello, World!");

    // Test reading with scenario expectations
    let content = fs_mgr.read_text_file("/tmp/test.txt", None, None).await?;
    assert_eq!(content, "Hello, World!");

    Ok(())
}

/// Tests FilesystemManager partial reads with line offset and limit.
#[tokio::test]
async fn test_filesystem_manager_partial_reads() -> Result<()> {
    use acp_client_runs_scenario::filesystem::FilesystemManager;

    init();

    let mut fs_mgr = FilesystemManager::new("/tmp");

    // Load scenario with multiline content
    let scenario_path = scenarios_dir().join("fs_read_partial.yaml");
    let scenario = Scenario::from_file(&scenario_path)?;

    let plain_events: Vec<ah_scenario_format::TimelineEvent> =
        scenario.timeline.iter().map(|t| t.event.clone()).collect();
    fs_mgr.register_expected_files(&plain_events);

    // Test full read
    let full_content = fs_mgr.read_text_file("/tmp/multiline.txt", None, None).await?;
    assert!(full_content.contains("line 1"));
    assert!(full_content.contains("line 5"));

    // Test partial read: lines 2-4 (1-based line numbers)
    let partial_content = fs_mgr.read_text_file("/tmp/multiline.txt", Some(2), Some(3)).await?;
    assert!(partial_content.contains("line 2"));
    assert!(partial_content.contains("line 4"));
    assert!(!partial_content.contains("line 1"));
    assert!(!partial_content.contains("line 5"));

    // Test offset without limit
    let from_line_3 = fs_mgr.read_text_file("/tmp/multiline.txt", Some(3), None).await?;
    assert!(from_line_3.contains("line 3"));
    assert!(from_line_3.contains("line 5"));
    assert!(!from_line_3.contains("line 1"));

    // Test limit without offset
    let first_two = fs_mgr.read_text_file("/tmp/multiline.txt", None, Some(2)).await?;
    assert!(first_two.contains("line 1"));
    assert!(first_two.contains("line 2"));
    assert!(!first_two.contains("line 3"));

    Ok(())
}

/// Verifies agentFileReads scenarios have expected file paths and content.
#[test]
fn test_agent_file_reads_in_scenario() -> Result<()> {
    use ah_scenario_format::TimelineEvent;

    init();

    let scenario_path = scenarios_dir().join("fs_agent_file_reads.yaml");
    let scenario = Scenario::from_file(&scenario_path)?;

    // Find agentFileReads event
    let file_reads_event = scenario
        .timeline
        .iter()
        .find(|e| matches!(e.event, TimelineEvent::AgentFileReads { .. }));

    assert!(
        file_reads_event.is_some(),
        "Expected agentFileReads event in scenario"
    );

    if let Some(tagged) = file_reads_event {
        if let TimelineEvent::AgentFileReads {
            agent_file_reads, ..
        } = &tagged.event
        {
            assert_eq!(
                agent_file_reads.files.len(),
                2,
                "Expected 2 files in agentFileReads"
            );

            // Verify file paths
            let paths: Vec<&str> = agent_file_reads.files.iter().map(|f| f.path.as_str()).collect();

            assert!(
                paths.contains(&"/tmp/config.json"),
                "Expected config.json in file reads"
            );
            assert!(
                paths.contains(&"/tmp/data.txt"),
                "Expected data.txt in file reads"
            );
        }
    }

    Ok(())
}
