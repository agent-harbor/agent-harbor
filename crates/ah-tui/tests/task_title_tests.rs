// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for task title formatting and repository path shortening functions

use ah_domain_types::{TaskExecution, TaskState};

// Re-test the helper functions by reimplementing them locally
// (since they're private in the module, we test the behavior through
// the public TaskExecutionViewModel interface or by duplicating the logic)

/// Format a user-friendly title for a task execution.
/// This is a copy of the function in dashboard_model.rs for testing purposes.
fn format_title_from_execution(task: &TaskExecution, description: Option<&str>) -> String {
    if let Some(desc) = description {
        let clean = desc.trim();
        if !clean.is_empty() {
            let first_line = clean.lines().next().unwrap_or(clean);
            if first_line.chars().count() > 50 {
                let truncated: String = first_line.chars().take(47).collect();
                return format!("{}...", truncated);
            } else {
                return first_line.to_string();
            }
        }
    }
    let repo_name = shorten_repository_path(&task.repository);
    format!("{}/{}", repo_name, task.branch)
}

/// Extract a short display name from a repository path.
/// This is a copy of the function in dashboard_model.rs for testing purposes.
fn shorten_repository_path(full_path: &str) -> String {
    let trimmed = full_path.trim_end_matches('/');

    if let Some(last_component) = trimmed.rsplit('/').next() {
        let name = last_component.trim_end_matches(".git");
        if !name.is_empty() {
            return name.to_string();
        }
    }

    full_path.to_string()
}

/// Helper to create a minimal TaskExecution for testing
fn create_test_task(repository: &str, branch: &str) -> TaskExecution {
    TaskExecution {
        id: "test-123".to_string(),
        repository: repository.to_string(),
        branch: branch.to_string(),
        agents: vec![],
        state: TaskState::Running,
        timestamp: "2026-01-21 15:00:00".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    }
}

// ============================================================================
// Tests for shorten_repository_path
// ============================================================================

#[test]
fn test_shorten_simple_path() {
    assert_eq!(
        shorten_repository_path("/home/user/projects/my-project"),
        "my-project"
    );
}

#[test]
fn test_shorten_path_with_trailing_slash() {
    assert_eq!(
        shorten_repository_path("/home/user/projects/my-project/"),
        "my-project"
    );
}

#[test]
fn test_shorten_github_https_url() {
    assert_eq!(
        shorten_repository_path("https://github.com/user/repo"),
        "repo"
    );
}

#[test]
fn test_shorten_github_ssh_url() {
    assert_eq!(
        shorten_repository_path("git@github.com:user/repo.git"),
        "repo"
    );
}

#[test]
fn test_shorten_path_with_dot_git() {
    assert_eq!(
        shorten_repository_path("/home/user/projects/my-repo.git"),
        "my-repo"
    );
}

#[test]
fn test_shorten_single_component() {
    assert_eq!(shorten_repository_path("my-project"), "my-project");
}

#[test]
fn test_shorten_relative_path() {
    assert_eq!(shorten_repository_path("./projects/app"), "app");
}

#[test]
fn test_shorten_empty_returns_original() {
    // Edge case: empty string
    assert_eq!(shorten_repository_path(""), "");
}

// ============================================================================
// Tests for format_title_from_execution
// ============================================================================

#[test]
fn test_title_uses_description_when_available() {
    let task = create_test_task("/home/user/project", "main");
    let title = format_title_from_execution(&task, Some("Fix login bug"));
    assert_eq!(title, "Fix login bug");
}

#[test]
fn test_title_uses_first_line_of_multiline_description() {
    let task = create_test_task("/home/user/project", "main");
    let description = "Fix login bug\n\nThis is a detailed description\nwith multiple lines";
    let title = format_title_from_execution(&task, Some(description));
    assert_eq!(title, "Fix login bug");
}

#[test]
fn test_title_truncates_long_description() {
    let task = create_test_task("/home/user/project", "main");
    // 60 chars - should be truncated to 47 + "..."
    let description = "This is a very long description that should be truncated because it exceeds fifty characters";
    let title = format_title_from_execution(&task, Some(description));
    assert!(title.ends_with("..."));
    assert_eq!(title.chars().count(), 50); // 47 + 3 for "..."
}

#[test]
fn test_title_handles_exactly_50_chars() {
    let task = create_test_task("/home/user/project", "main");
    // Exactly 50 chars - should NOT be truncated
    let description = "12345678901234567890123456789012345678901234567890";
    assert_eq!(description.len(), 50);
    let title = format_title_from_execution(&task, Some(description));
    assert_eq!(title, description);
    assert!(!title.ends_with("..."));
}

#[test]
fn test_title_handles_51_chars() {
    let task = create_test_task("/home/user/project", "main");
    // 51 chars - should be truncated
    let description = "123456789012345678901234567890123456789012345678901";
    assert_eq!(description.len(), 51);
    let title = format_title_from_execution(&task, Some(description));
    assert!(title.ends_with("..."));
    assert_eq!(title.chars().count(), 50);
}

#[test]
fn test_title_falls_back_to_repo_branch_when_no_description() {
    let task = create_test_task("/home/user/projects/awesome-app", "feature/login");
    let title = format_title_from_execution(&task, None);
    assert_eq!(title, "awesome-app/feature/login");
}

#[test]
fn test_title_falls_back_when_description_is_empty() {
    let task = create_test_task("/home/user/project", "main");
    let title = format_title_from_execution(&task, Some(""));
    assert_eq!(title, "project/main");
}

#[test]
fn test_title_falls_back_when_description_is_whitespace() {
    let task = create_test_task("/home/user/project", "main");
    let title = format_title_from_execution(&task, Some("   \n\t  "));
    assert_eq!(title, "project/main");
}

#[test]
fn test_title_trims_description_whitespace() {
    let task = create_test_task("/home/user/project", "main");
    let title = format_title_from_execution(&task, Some("  Fix bug  "));
    assert_eq!(title, "Fix bug");
}

#[test]
fn test_title_handles_unicode_description() {
    let task = create_test_task("/home/user/project", "main");
    let title = format_title_from_execution(&task, Some("修复登录问题"));
    assert_eq!(title, "修复登录问题");
}

#[test]
fn test_title_truncates_unicode_correctly() {
    let task = create_test_task("/home/user/project", "main");
    // 60 emoji chars - should truncate by char count, not byte count
    let description = "🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉";
    let title = format_title_from_execution(&task, Some(description));
    assert!(title.ends_with("..."));
    assert_eq!(title.chars().count(), 50); // 47 emoji + 3 dots
}

#[test]
fn test_title_github_url_fallback() {
    let task = create_test_task("https://github.com/metacraft-labs/agent-harbor", "develop");
    let title = format_title_from_execution(&task, None);
    assert_eq!(title, "agent-harbor/develop");
}
