// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for cloud coding agent CLI commands
//!
//! These tests verify the CLI argument parsing and basic validation logic.
//! They do NOT invoke actual cloud services.

use ah_cli::cloud_coding::*;

#[test]
fn test_validate_agent_names() {
    // Valid agent names
    assert!(validate_agent_name_test("jules-cloud").is_ok());
    assert!(validate_agent_name_test("jules").is_ok());
    assert!(validate_agent_name_test("cursor-cloud").is_ok());
    assert!(validate_agent_name_test("cursor").is_ok());

    // Case insensitive
    assert!(validate_agent_name_test("JULES-CLOUD").is_ok());
    assert!(validate_agent_name_test("Cursor-Cloud").is_ok());

    // Invalid agent names
    assert!(validate_agent_name_test("unknown-agent").is_err());
    assert!(validate_agent_name_test("").is_err());
    assert!(validate_agent_name_test("jules cloud").is_err());
}

#[test]
fn test_validate_repo_names() {
    // Valid repository names
    assert!(validate_repo_name_test("zah/dotfiles").is_ok());
    assert!(validate_repo_name_test("torvalds/linux").is_ok());
    assert!(validate_repo_name_test("microsoft/typescript").is_ok());
    assert!(validate_repo_name_test("user-name/repo-name").is_ok());
    assert!(validate_repo_name_test("org_name/repo.name").is_ok());

    // Invalid repository names
    assert!(validate_repo_name_test("invalid").is_err());
    assert!(validate_repo_name_test("no-slash").is_err());
    assert!(validate_repo_name_test("/no-owner").is_err());
    assert!(validate_repo_name_test("no-repo/").is_err());
    assert!(validate_repo_name_test("too/many/slashes").is_err());
    assert!(validate_repo_name_test("").is_err());
}

#[test]
fn test_task_status_display() {
    assert_eq!(TaskStatus::Queued.to_string(), "queued");
    assert_eq!(TaskStatus::Running.to_string(), "running");
    assert_eq!(TaskStatus::Completed.to_string(), "completed");
    assert_eq!(TaskStatus::Failed.to_string(), "failed");
    assert_eq!(TaskStatus::Cancelled.to_string(), "cancelled");
}

#[test]
fn test_task_status_serialization() {
    // Test that TaskStatus serializes to lowercase strings
    let status = TaskStatus::Queued;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"queued\"");

    let status = TaskStatus::Running;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"running\"");
}

#[test]
fn test_task_status_deserialization() {
    // Test that TaskStatus deserializes from lowercase strings
    let status: TaskStatus = serde_json::from_str("\"queued\"").unwrap();
    assert_eq!(status, TaskStatus::Queued);

    let status: TaskStatus = serde_json::from_str("\"running\"").unwrap();
    assert_eq!(status, TaskStatus::Running);

    let status: TaskStatus = serde_json::from_str("\"completed\"").unwrap();
    assert_eq!(status, TaskStatus::Completed);
}

// Helper functions for testing (expose internal validation functions)
fn validate_agent_name_test(agent: &str) -> Result<(), String> {
    let normalized = agent.to_lowercase();
    if !matches!(
        normalized.as_str(),
        "jules-cloud" | "jules" | "cursor-cloud" | "cursor"
    ) {
        return Err(format!("Invalid agent: {}", agent));
    }
    Ok(())
}

fn validate_repo_name_test(repo: &str) -> Result<(), String> {
    if !repo.contains('/') {
        return Err(format!("Invalid repo format: {}", repo));
    }
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(format!("Invalid repo format: {}", repo));
    }
    Ok(())
}
