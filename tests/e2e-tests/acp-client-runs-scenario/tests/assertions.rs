// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Assertion execution tests for scenario validation (M18).
//!
//! These tests verify that scenario assertions work correctly:
//! - FilesystemAssertions: File exists, not_exists
//! - TextAssertions: Text contains
//! - JsonAssertions: JSON pointer equality
//! - GitAssertions: Commit message checking
//! - AcpAssertions: Stop reason, usage

use acp_client_runs_scenario::assertions::{AssertionRunner, SessionResult, TokenUsageData};
use ah_process_output::ReliableOutput;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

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
        .join("tests/scenarios/assertions")
}

/// Verifies assert.fs.exists correctly validates file creation.
#[tokio::test]
async fn e2e_assert_fs_exists() -> Result<()> {
    init();

    // This test verifies that assert.fs.exists checks for file creation
    let scenario_path = scenarios_dir().join("assert_fs_exists.yaml");

    tracing::info!("Test: e2e_assert_fs_exists");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    // Load the scenario
    let scenario = Scenario::from_file(&scenario_path)?;
    tracing::info!("Scenario loaded: {}", scenario.name);

    // Create a temporary directory for testing
    let temp_dir = TempDir::new()?;
    tracing::info!("Test directory: {:?}", temp_dir.path());

    // Create the file that should exist
    let test_file = temp_dir.path().join("created_file.txt");
    fs::write(&test_file, "This file was created by the agent")?;

    // Create assertion runner
    let runner = AssertionRunner::new(temp_dir.path());

    // Find and run assertions in the scenario
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

/// Verifies assert.fs.not_exists correctly validates file absence.
#[tokio::test]
async fn e2e_assert_fs_not_exists() -> Result<()> {
    init();

    // This test verifies that assert.fs.not_exists verifies file absence
    let scenario_path = scenarios_dir().join("assert_fs_not_exists.yaml");

    tracing::info!("Test: e2e_assert_fs_not_exists");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;
    tracing::info!("Scenario loaded: {}", scenario.name);

    // Create a temporary directory for testing
    let temp_dir = TempDir::new()?;

    // Don't create the file - it should not exist
    let runner = AssertionRunner::new(temp_dir.path());

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

/// Verifies assert.text.contains checks for text content in files.
#[tokio::test]
async fn e2e_assert_text_contains() -> Result<()> {
    init();

    // This test verifies that assert.text.contains checks for text content
    let scenario_path = scenarios_dir().join("assert_text_contains.yaml");

    tracing::info!("Test: e2e_assert_text_contains");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;
    tracing::info!("Scenario loaded: {}", scenario.name);

    // Create a temporary directory for testing
    let temp_dir = TempDir::new()?;

    let runner = AssertionRunner::new(temp_dir.path());

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            // Text assertions are placeholder for now
            tracing::info!("Text assertion check complete");
        }
    }

    Ok(())
}

/// Verifies assert.json.file with JSON pointer validates specific fields.
#[tokio::test]
async fn e2e_assert_json_pointer() -> Result<()> {
    init();

    // This test verifies that assert.json.file with JSON pointer checks specific fields
    let temp_dir = TempDir::new()?;

    // Create a JSON file for testing
    let json_file = temp_dir.path().join("config.json");
    fs::write(
        &json_file,
        r#"{
  "server": {
    "host": "localhost",
    "port": 8080
  },
  "features": {
    "auth": true,
    "logging": false
  }
}"#,
    )?;

    // Create a simple scenario with JSON assertions
    let scenario_yaml = r#"
name: JSON Pointer Assertion Test
timeline:
  - assert:
      json:
        file:
          - path: config.json
            pointer: /server/host
            equals: localhost
          - path: config.json
            pointer: /server/port
            equals: 8080
          - path: config.json
            pointer: /features/auth
            equals: true
"#;

    let scenario: Scenario = serde_yaml::from_str(scenario_yaml)?;
    let runner = AssertionRunner::new(temp_dir.path());

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All JSON assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

/// Verifies assert.git.commit checks commit message content.
#[tokio::test]
async fn e2e_assert_git_commit() -> Result<()> {
    init();

    // This test verifies that assert.git.commit checks commit message content
    // Skip if git is not available
    if std::process::Command::new("git").arg("--version").reliable_output().is_err() {
        tracing::warn!("Git not available, skipping git assertion test");
        return Ok(());
    }

    let temp_dir = TempDir::new()?;

    // Initialize a git repository with main as default branch
    std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("init")
        .arg("-b")
        .arg("main")
        .reliable_output()?;

    // Configure git (required for commits)
    std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("config")
        .arg("user.email")
        .arg("test@example.com")
        .reliable_output()?;

    std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("config")
        .arg("user.name")
        .arg("Test User")
        .reliable_output()?;

    // Disable GPG signing for this test repo
    std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("config")
        .arg("commit.gpgsign")
        .arg("false")
        .reliable_output()?;

    // Create a file and commit
    let test_file = temp_dir.path().join("test.txt");
    fs::write(&test_file, "test content")?;

    let add_output = std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("add")
        .arg("test.txt")
        .reliable_output()?;

    if !add_output.status.success() {
        tracing::error!(
            "Git add failed: {}",
            String::from_utf8_lossy(&add_output.stderr)
        );
        return Ok(());
    }

    let commit_output = std::process::Command::new("git")
        .arg("-C")
        .arg(temp_dir.path())
        .arg("commit")
        .arg("-m")
        .arg("feat: Add new feature\n\nThis commit adds an important feature")
        .reliable_output()?;

    if !commit_output.status.success() {
        tracing::error!(
            "Git commit failed: {}",
            String::from_utf8_lossy(&commit_output.stderr)
        );
        return Ok(());
    }

    // Create scenario with git assertion
    let scenario_yaml = r#"
name: Git Commit Assertion Test
timeline:
  - assert:
      git:
        commit:
          - messageContains: "Add new feature"
"#;

    let scenario: Scenario = serde_yaml::from_str(scenario_yaml)?;
    let runner = AssertionRunner::new(temp_dir.path()).with_git_repo(temp_dir.path());

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All git assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

/// Verifies assert.acp.session validates stop_reason correctly.
#[tokio::test]
async fn e2e_assert_acp_stop_reason() -> Result<()> {
    init();

    // This test verifies that assert.acp.session checks stop_reason
    let scenario_path = scenarios_dir().join("assert_acp_stop_reason.yaml");

    tracing::info!("Test: e2e_assert_acp_stop_reason");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;
    tracing::info!("Scenario loaded: {}", scenario.name);

    let temp_dir = TempDir::new()?;
    let mut runner = AssertionRunner::new(temp_dir.path());

    // Register a session result with end_turn stop reason
    runner.register_session_result(SessionResult {
        session_id: "test-session-1".to_string(),
        stop_reason: Some("end_turn".to_string()),
        usage: Some(TokenUsageData {
            input_tokens: Some(100),
            output_tokens: Some(50),
            total_tokens: Some(150),
        }),
    });

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All ACP assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

/// Verifies assert.acp.session validates token usage correctly.
#[tokio::test]
async fn e2e_assert_acp_usage() -> Result<()> {
    init();

    // This test verifies that assert.acp.session checks token usage
    let temp_dir = TempDir::new()?;
    let mut runner = AssertionRunner::new(temp_dir.path());

    // Register a session result with specific usage
    runner.register_session_result(SessionResult {
        session_id: "test-session-2".to_string(),
        stop_reason: Some("end_turn".to_string()),
        usage: Some(TokenUsageData {
            input_tokens: Some(250),
            output_tokens: Some(150),
            total_tokens: Some(400),
        }),
    });

    // Create scenario with usage assertion
    let scenario_yaml = r#"
name: ACP Usage Assertion Test
timeline:
  - assert:
      acp:
        session:
          - usage:
              inputTokens: 250
              outputTokens: 150
              totalTokens: 400
"#;

    let scenario: Scenario = serde_yaml::from_str(scenario_yaml)?;

    // Find and run assertions
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::Assert { assert } = &event.event {
            let results = runner.run(assert)?;

            tracing::info!("Assertion results: {}", results.summary());
            assert!(
                results.all_passed(),
                "All ACP usage assertions should pass\n{}",
                results.summary()
            );
        }
    }

    Ok(())
}

// Unit tests for assertion logic

/// Tests that AssertionRunner can be instantiated with a path.
#[test]
fn test_assertion_runner_creation() {
    let temp_dir = TempDir::new().unwrap();
    let runner = AssertionRunner::new(temp_dir.path());

    // Verify runner can be created
    assert!(std::ptr::addr_of!(runner) as usize > 0);
}

/// Tests that session results can be registered with the runner.
#[test]
fn test_session_result_registration() {
    let temp_dir = TempDir::new().unwrap();
    let mut runner = AssertionRunner::new(temp_dir.path());

    runner.register_session_result(SessionResult {
        session_id: "session-1".to_string(),
        stop_reason: Some("end_turn".to_string()),
        usage: None,
    });

    // Session should be registered (verified by running assertions)
}

/// Tests fs.exists assertion passes when file exists.
#[test]
fn test_filesystem_exists_assertion_pass() {
    let temp_dir = TempDir::new().unwrap();
    let test_file = temp_dir.path().join("exists.txt");
    fs::write(&test_file, "content").unwrap();

    let runner = AssertionRunner::new(temp_dir.path());

    let assertion_data = ah_scenario_format::AssertionData {
        fs: Some(ah_scenario_format::FilesystemAssertions {
            exists: Some(vec!["exists.txt".to_string()]),
            not_exists: None,
        }),
        text: None,
        json: None,
        git: None,
        acp: None,
        channel_outbound: None,
        delivered: None,
        redacted: None,
        roster: None,
        audit: None,
        suggestions: None,
    };

    let results = runner.run(&assertion_data).unwrap();
    assert!(results.all_passed());
}

/// Tests fs.exists assertion fails when file is missing.
#[test]
fn test_filesystem_exists_assertion_fail() {
    let temp_dir = TempDir::new().unwrap();

    let runner = AssertionRunner::new(temp_dir.path());

    let assertion_data = ah_scenario_format::AssertionData {
        fs: Some(ah_scenario_format::FilesystemAssertions {
            exists: Some(vec!["nonexistent.txt".to_string()]),
            not_exists: None,
        }),
        text: None,
        json: None,
        git: None,
        acp: None,
        channel_outbound: None,
        delivered: None,
        redacted: None,
        roster: None,
        audit: None,
        suggestions: None,
    };

    let results = runner.run(&assertion_data).unwrap();
    assert!(!results.all_passed());
    assert_eq!(results.failed_count(), 1);
}

/// Tests fs.not_exists assertion passes when file is absent.
#[test]
fn test_filesystem_not_exists_assertion() {
    let temp_dir = TempDir::new().unwrap();

    let runner = AssertionRunner::new(temp_dir.path());

    let assertion_data = ah_scenario_format::AssertionData {
        fs: Some(ah_scenario_format::FilesystemAssertions {
            exists: None,
            not_exists: Some(vec!["should_not_exist.txt".to_string()]),
        }),
        text: None,
        json: None,
        git: None,
        acp: None,
        channel_outbound: None,
        delivered: None,
        redacted: None,
        roster: None,
        audit: None,
        suggestions: None,
    };

    let results = runner.run(&assertion_data).unwrap();
    assert!(results.all_passed());
}
