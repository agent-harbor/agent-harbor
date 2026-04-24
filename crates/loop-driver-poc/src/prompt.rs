// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Implementation agent prompt generation.
//!
//! This module generates the implementation agent prompt from a parsed status file,
//! following the template defined in Implementation-Agent.md.

use crate::status_file::StatusFile;
use ah_lib_loader::AhLib;
use std::path::Path;
use tracing::debug;

/// Generate the implementation agent prompt from a status file.
///
/// This uses the exact template from Implementation-Agent.md, substituting the
/// status file path and incorporating milestone information.
///
/// # Arguments
///
/// * `status_file` - The parsed status file
/// * `status_file_path` - Absolute path to the status file (for agent reference)
///
/// # Returns
///
/// A formatted prompt string ready to send to the implementation agent.
pub fn generate_implementation_prompt(
    _status_file: &StatusFile,
    status_file_path: &Path,
) -> String {
    generate_implementation_prompt_with_ahlib(_status_file, status_file_path, &AhLib::default())
}

/// Generate the implementation agent prompt, loading the system prompt from
/// ah-lib when available.
///
/// If the `Implementation-Agent.md` spec is found in ah-lib, it is used as the
/// base system prompt. Otherwise, the inline template is used as a fallback.
pub fn generate_implementation_prompt_with_ahlib(
    _status_file: &StatusFile,
    status_file_path: &Path,
    ah_lib: &AhLib,
) -> String {
    let path_str = status_file_path.display().to_string();

    // Try to load the Implementation-Agent prompt from ah-lib
    if let Ok(agent_prompt) = ah_lib.agent_prompt("Implementation-Agent") {
        debug!("Loaded Implementation-Agent prompt from ah-lib");
        let mut prompt = agent_prompt;
        prompt.push_str("\n\n# STATUS FILE\n");
        prompt.push_str(&format!("{}\n", path_str));
        return prompt;
    }

    debug!("Implementation-Agent prompt not found in ah-lib, using inline template");

    // Inline fallback — the original hardcoded prompt
    let mut prompt = String::new();

    prompt.push_str("You are an AI coding agent working on a long-horizon development task.\n\n");
    prompt.push_str("# YOUR TASK\n\n");
    prompt.push_str(&format!(
        "Read the status file at `{}` and implement the next incomplete\n",
        path_str
    ));
    prompt.push_str(
        "milestone. The status file follows the format described in Status-Files.md.\n\n",
    );

    prompt.push_str("# WORKFLOW\n\n");
    prompt.push_str(
        "1. **Understand the Milestone**: Read the milestone description, deliverables,\n",
    );
    prompt.push_str(
        "   and verification criteria carefully. Understand what \"done\" looks like.\n\n",
    );

    prompt.push_str("2. **Implement Deliverables**: Work through each unchecked deliverable:\n");
    prompt.push_str("   - Write the necessary code changes\n");
    prompt.push_str("   - Check the deliverable box [x] when complete\n");
    prompt.push_str("   - Commit logical units of work frequently\n\n");

    prompt.push_str(
        "3. **Run Verification**: Execute each verification command to confirm correctness.\n",
    );
    prompt.push_str("   If tests fail, debug and fix before proceeding.\n\n");

    prompt.push_str(
        "4. **Update Status**: When all deliverables are checked and verification passes,\n",
    );
    prompt.push_str("   update the milestone status to \"completed\".\n\n");

    prompt.push_str("# CONSTRAINTS\n\n");
    prompt.push_str("- Stay focused on the current milestone. Do not skip ahead.\n");
    prompt.push_str(
        "- If you encounter a blocking technical challenge you cannot resolve, document\n",
    );
    prompt.push_str("  it clearly in the status file and proceed with what you can complete.\n");
    prompt.push_str(
        "- Keep the status file up to date—it is your primary communication channel with\n",
    );
    prompt.push_str("  the orchestration system.\n\n");

    prompt.push_str("# STATUS FILE\n");
    prompt.push_str(&format!("{}\n", path_str));

    prompt
}

/// Generate a context-aware prompt that includes milestone details.
///
/// This variant includes the current milestone's deliverables and verification
/// information directly in the prompt for better context.
///
/// # Arguments
///
/// * `status_file` - The parsed status file
/// * `status_file_path` - Absolute path to the status file
///
/// # Returns
///
/// A formatted prompt with inline milestone context.
#[allow(dead_code)]
pub fn generate_implementation_prompt_with_context(
    status_file: &StatusFile,
    status_file_path: &Path,
) -> String {
    generate_implementation_prompt_with_context_ahlib(
        status_file,
        status_file_path,
        &AhLib::default(),
    )
}

/// Generate a context-aware prompt that includes milestone details and loads
/// the agent system prompt from ah-lib when available.
#[allow(dead_code)]
pub fn generate_implementation_prompt_with_context_ahlib(
    status_file: &StatusFile,
    status_file_path: &Path,
    ah_lib: &AhLib,
) -> String {
    let base_prompt =
        generate_implementation_prompt_with_ahlib(status_file, status_file_path, ah_lib);

    // Add context section if we have a current milestone
    if let Some(milestone) = status_file.get_current_milestone() {
        let mut context = String::new();

        context.push_str("\n# CURRENT MILESTONE CONTEXT\n\n");
        context.push_str(&format!("**{}**: {}\n\n", milestone.id, milestone.title));

        if let Some(ref desc) = milestone.description {
            context.push_str(&format!("{}\n\n", desc));
        }

        context.push_str("## Deliverables\n\n");
        for deliverable in &milestone.deliverables {
            let checkbox = if deliverable.completed { "[x]" } else { "[ ]" };
            context.push_str(&format!("- {} {}\n", checkbox, deliverable.description));
        }

        if !milestone.verification.is_empty() {
            context.push_str("\n## Verification\n\n");
            for test in &milestone.verification {
                context.push_str(&format!("- **{}**\n", test.test_name));
                context.push_str(&format!("  Description: {}\n", test.description));
                context.push_str(&format!("  Status: {:?}\n", test.status));
                if let Some(ref file) = test.file {
                    context.push_str(&format!("  File: {}\n", file));
                }
                context.push('\n');
            }
        }

        base_prompt + &context
    } else {
        base_prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status_file::{Deliverable, Milestone, MilestoneStatus, StatusFile};

    /// Tests basic implementation prompt contains required sections.
    #[test]
    fn test_generate_basic_prompt() {
        let status_file = StatusFile {
            title: "Test Project".to_string(),
            current_milestone: "M0".to_string(),
            next_steps: Some("Implement features".to_string()),
            last_updated: Some("2026-01-16".to_string()),
            milestones: vec![],
        };

        let path = Path::new("/tmp/test.status.org");
        let prompt = generate_implementation_prompt(&status_file, path);

        assert!(prompt.contains("You are an AI coding agent"));
        assert!(prompt.contains("/tmp/test.status.org"));
        assert!(prompt.contains("# YOUR TASK"));
        assert!(prompt.contains("# WORKFLOW"));
        assert!(prompt.contains("# CONSTRAINTS"));
    }

    /// Tests prompt generation loads from ah-lib when available.
    #[test]
    fn test_generate_prompt_with_ahlib() {
        let ah_lib = AhLib::embedded();
        let status_file = StatusFile {
            title: "Test Project".to_string(),
            current_milestone: "M0".to_string(),
            next_steps: Some("Implement features".to_string()),
            last_updated: Some("2026-01-16".to_string()),
            milestones: vec![],
        };

        let path = Path::new("/tmp/test.status.org");
        let prompt = generate_implementation_prompt_with_ahlib(&status_file, path, &ah_lib);

        // Should contain the status file path
        assert!(prompt.contains("/tmp/test.status.org"));
        // Should contain content from the Implementation-Agent.md spec
        assert!(prompt.contains("STATUS FILE"));
    }

    /// Tests prompt generation with milestone context and deliverables.
    #[test]
    fn test_generate_prompt_with_context() {
        let milestone = Milestone {
            id: "M0".to_string(),
            title: "Initial Setup".to_string(),
            status: MilestoneStatus::InProgress,
            description: Some("Set up the project".to_string()),
            deliverables: vec![
                Deliverable {
                    description: "Create README".to_string(),
                    completed: true,
                },
                Deliverable {
                    description: "Add tests".to_string(),
                    completed: false,
                },
            ],
            verification: vec![],
        };

        let status_file = StatusFile {
            title: "Test Project".to_string(),
            current_milestone: "M0".to_string(),
            next_steps: None,
            last_updated: None,
            milestones: vec![milestone],
        };

        let path = Path::new("/tmp/test.status.org");
        let prompt = generate_implementation_prompt_with_context(&status_file, path);

        assert!(prompt.contains("# CURRENT MILESTONE CONTEXT"));
        assert!(prompt.contains("**M0**: Initial Setup"));
        assert!(prompt.contains("Set up the project"));
        assert!(prompt.contains("[x] Create README"));
        assert!(prompt.contains("[ ] Add tests"));
    }
}
