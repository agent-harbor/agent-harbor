// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Status file parser for org-mode status files.
//!
//! This module parses org-mode status files following the format defined in
//! Status-Files.md. It extracts milestones, deliverables, and verification
//! commands to support milestone-based agent execution.
//!
//! # Format Overview
//!
//! Status files use Emacs Org-mode format with:
//! - Document-level properties in a `* Document` section
//! - Milestones as `** M<N>: <Name>` headers
//! - Deliverables as checkbox items under `*** Deliverables`
//! - Verification commands under `*** Verification`
//!
//! See: https://orgmode.org/manual/Properties-and-Columns.html

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// A parsed status file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusFile {
    /// Document title (from #+TITLE:)
    pub title: String,

    /// Current milestone ID (from :current_milestone: property)
    pub current_milestone: String,

    /// Next steps (from :next_steps: property)
    pub next_steps: Option<String>,

    /// Last updated date (from :last_updated: property)
    pub last_updated: Option<String>,

    /// All milestones in the file
    pub milestones: Vec<Milestone>,
}

/// A single milestone within a status file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Milestone {
    /// Milestone ID (e.g., "M0", "M1", "M2")
    pub id: String,

    /// Milestone title (everything after "M<N>: ")
    pub title: String,

    /// Current status (from :status: property)
    pub status: MilestoneStatus,

    /// Optional milestone description (content before first subsection)
    pub description: Option<String>,

    /// List of deliverables
    pub deliverables: Vec<Deliverable>,

    /// Verification test entries
    pub verification: Vec<VerificationTest>,
}

/// Status of a milestone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MilestoneStatus {
    /// Milestone is planned but not started
    Planned,

    /// Milestone is currently being worked on
    #[serde(rename = "in_progress")]
    InProgress,

    /// Milestone is completed
    Completed,

    /// Milestone is blocked
    Blocked,
}

/// A deliverable item (checkbox).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Deliverable {
    /// Description text
    pub description: String,

    /// Whether the deliverable is completed (checkbox marked [x])
    pub completed: bool,
}

/// A verification test entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationTest {
    /// Test name
    pub test_name: String,

    /// File path containing the test (optional for pending tests)
    pub file: Option<String>,

    /// Description of what the test verifies
    pub description: String,

    /// Test status
    pub status: TestStatus,
}

/// Status of a verification test.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TestStatus {
    /// Test is pending (not yet implemented)
    Pending,

    /// Test is passing
    Passing,

    /// Test is failing
    Failing,
}

impl StatusFile {
    /// Parse a status file from a path.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the `.status.org` file
    ///
    /// # Returns
    ///
    /// A parsed `StatusFile` structure.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - File cannot be read
    /// - File is not valid org-mode format
    /// - Required properties are missing
    pub fn parse(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read status file: {}", path.display()))?;

        Self::parse_from_string(&content)
    }

    /// Parse a status file from a string.
    ///
    /// # Arguments
    ///
    /// * `content` - The org-mode file content
    ///
    /// # Returns
    ///
    /// A parsed `StatusFile` structure.
    pub fn parse_from_string(content: &str) -> Result<Self> {
        let lines: Vec<&str> = content.lines().collect();

        // Extract title
        let title = Self::extract_title(&lines)?;

        // Extract document properties
        let doc_props = Self::extract_document_properties(&lines)?;
        let current_milestone = doc_props
            .get("current_milestone")
            .ok_or_else(|| anyhow!("Missing required property: current_milestone"))?
            .clone();
        let next_steps = doc_props.get("next_steps").cloned();
        let last_updated = doc_props.get("last_updated").cloned();

        // Find and parse all milestones
        let milestones = Self::parse_milestones(&lines)?;

        Ok(StatusFile {
            title,
            current_milestone,
            next_steps,
            last_updated,
            milestones,
        })
    }

    /// Get the current milestone.
    ///
    /// # Returns
    ///
    /// Reference to the milestone identified by `current_milestone` property,
    /// or `None` if not found.
    pub fn get_current_milestone(&self) -> Option<&Milestone> {
        self.milestones.iter().find(|m| m.id == self.current_milestone)
    }

    /// Extract the document title from #+TITLE: line.
    fn extract_title(lines: &[&str]) -> Result<String> {
        for line in lines {
            let trimmed = line.trim();
            if trimmed.starts_with("#+TITLE:") {
                return Ok(trimmed.strip_prefix("#+TITLE:").unwrap().trim().to_string());
            }
        }
        Err(anyhow!("Missing #+TITLE: in status file"))
    }

    /// Extract document-level properties from the * Document section.
    fn extract_document_properties(lines: &[&str]) -> Result<HashMap<String, String>> {
        // Find the "* Document" section
        let mut in_document = false;
        let mut in_properties = false;
        let mut properties = HashMap::new();

        for line in lines {
            let trimmed = line.trim();

            // Check if we're entering the Document section
            if trimmed == "* Document" {
                in_document = true;
                continue;
            }

            // Exit if we hit another top-level section
            if in_document && trimmed.starts_with("* ") && trimmed != "* Document" {
                break;
            }

            // Track property drawer
            if in_document && trimmed == ":PROPERTIES:" {
                in_properties = true;
                continue;
            }

            if in_document && trimmed == ":END:" {
                in_properties = false;
                continue;
            }

            // Parse properties
            if in_document && in_properties && trimmed.starts_with(':') {
                if let Some((key, value)) = Self::parse_property_line(trimmed) {
                    properties.insert(key, value);
                }
            }
        }

        Ok(properties)
    }

    /// Parse a property line like ":key: value".
    fn parse_property_line(line: &str) -> Option<(String, String)> {
        // Property format: ":key: value"
        let line = line.trim();
        if !line.starts_with(':') {
            return None;
        }

        // Find the second colon
        let rest = &line[1..]; // Skip first ':'
        if let Some(colon_pos) = rest.find(':') {
            let key = rest[..colon_pos].trim().to_string();
            let value = rest[colon_pos + 1..].trim().to_string();
            Some((key, value))
        } else {
            None
        }
    }

    /// Parse all milestones from the file.
    fn parse_milestones(lines: &[&str]) -> Result<Vec<Milestone>> {
        let mut milestones = Vec::new();
        let mut i = 0;

        while i < lines.len() {
            let line = lines[i].trim();

            // Look for milestone headers: "** M<N>:"
            if line.starts_with("** M") {
                if let Some((milestone, consumed)) = Self::parse_milestone(lines, i)? {
                    milestones.push(milestone);
                    i += consumed;
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }

        Ok(milestones)
    }

    /// Parse a single milestone starting at the given line index.
    ///
    /// Returns (Milestone, number of lines consumed) or None if not a milestone.
    fn parse_milestone(lines: &[&str], start_idx: usize) -> Result<Option<(Milestone, usize)>> {
        let header = lines[start_idx].trim();

        // Parse milestone header: "** M<N>: <Title>"
        if !header.starts_with("** M") {
            return Ok(None);
        }

        // Extract ID and title
        let header_content = header.strip_prefix("** ").unwrap();
        let (id, title) = if let Some(colon_pos) = header_content.find(':') {
            let id = header_content[..colon_pos].trim().to_string();
            let title = header_content[colon_pos + 1..].trim().to_string();
            (id, title)
        } else {
            // No colon, treat entire header as ID
            (header_content.trim().to_string(), String::new())
        };

        // Find end of this milestone (next ** or end of file)
        let mut end_idx = start_idx + 1;
        while end_idx < lines.len() {
            let line = lines[end_idx].trim();
            if line.starts_with("** ") {
                break;
            }
            end_idx += 1;
        }

        let milestone_lines = &lines[start_idx..end_idx];

        // Parse milestone properties
        let status = Self::extract_milestone_status(milestone_lines)?;

        // Extract description (content before first *** subsection)
        let description = Self::extract_milestone_description(milestone_lines);

        // Parse deliverables
        let deliverables = Self::parse_deliverables(milestone_lines);

        // Parse verification tests
        let verification = Self::parse_verification(milestone_lines);

        let milestone = Milestone {
            id,
            title,
            status,
            description,
            deliverables,
            verification,
        };

        Ok(Some((milestone, end_idx - start_idx)))
    }

    /// Extract milestone status from :status: property.
    fn extract_milestone_status(lines: &[&str]) -> Result<MilestoneStatus> {
        let mut in_properties = false;

        for line in lines {
            let trimmed = line.trim();

            if trimmed == ":PROPERTIES:" {
                in_properties = true;
                continue;
            }

            if trimmed == ":END:" {
                in_properties = false;
                continue;
            }

            if in_properties && trimmed.starts_with(":status:") {
                if let Some((_, value)) = Self::parse_property_line(trimmed) {
                    return match value.to_lowercase().as_str() {
                        "planned" => Ok(MilestoneStatus::Planned),
                        "in_progress" => Ok(MilestoneStatus::InProgress),
                        "completed" => Ok(MilestoneStatus::Completed),
                        "blocked" => Ok(MilestoneStatus::Blocked),
                        _ => Err(anyhow!("Invalid milestone status: {}", value)),
                    };
                }
            }
        }

        // Default to planned if not specified
        Ok(MilestoneStatus::Planned)
    }

    /// Extract milestone description (content before subsections).
    fn extract_milestone_description(lines: &[&str]) -> Option<String> {
        let mut description_lines = Vec::new();
        let mut past_properties = false;

        for line in lines {
            let trimmed = line.trim();

            // Skip the milestone header
            if trimmed.starts_with("** ") {
                continue;
            }

            // Skip properties drawer
            if trimmed == ":PROPERTIES:" || trimmed == ":END:" {
                past_properties = trimmed == ":END:";
                continue;
            }

            if trimmed.starts_with(':') && !past_properties {
                continue; // Still in properties
            }

            // Stop at first subsection
            if trimmed.starts_with("*** ") {
                break;
            }

            // Collect description lines
            if past_properties && !trimmed.is_empty() {
                description_lines.push(trimmed);
            }
        }

        if description_lines.is_empty() {
            None
        } else {
            Some(description_lines.join("\n"))
        }
    }

    /// Parse deliverables from the *** Deliverables subsection.
    fn parse_deliverables(lines: &[&str]) -> Vec<Deliverable> {
        let mut deliverables = Vec::new();
        let mut in_deliverables = false;

        for line in lines {
            let trimmed = line.trim();

            // Look for "*** Deliverables" header
            if trimmed == "*** Deliverables" {
                in_deliverables = true;
                continue;
            }

            // Stop at next subsection
            if in_deliverables && trimmed.starts_with("*** ") {
                break;
            }

            // Parse checkbox items
            if in_deliverables {
                if let Some(deliverable) = Self::parse_checkbox(trimmed) {
                    deliverables.push(deliverable);
                }
            }
        }

        deliverables
    }

    /// Parse a checkbox line: "- [ ] Description" or "- [x] Description".
    fn parse_checkbox(line: &str) -> Option<Deliverable> {
        let line = line.trim();

        // Check for unchecked: "- [ ]"
        if let Some(rest) = line.strip_prefix("- [ ]") {
            return Some(Deliverable {
                description: rest.trim().to_string(),
                completed: false,
            });
        }

        // Check for checked: "- [x]" or "- [X]"
        if let Some(rest) = line.strip_prefix("- [x]") {
            return Some(Deliverable {
                description: rest.trim().to_string(),
                completed: true,
            });
        }

        if let Some(rest) = line.strip_prefix("- [X]") {
            return Some(Deliverable {
                description: rest.trim().to_string(),
                completed: true,
            });
        }

        None
    }

    /// Parse verification tests from the *** Verification subsection.
    fn parse_verification(lines: &[&str]) -> Vec<VerificationTest> {
        let mut tests = Vec::new();
        let mut in_verification = false;
        let mut current_test: Option<VerificationTest> = None;

        for line in lines {
            let trimmed = line.trim();

            // Look for "*** Verification" header
            if trimmed == "*** Verification" {
                in_verification = true;
                continue;
            }

            // Stop at next subsection
            if in_verification && trimmed.starts_with("*** ") {
                // Save any pending test
                if let Some(test) = current_test.take() {
                    tests.push(test);
                }
                break;
            }

            if in_verification {
                // Check if this is a new test entry starting with "- test_name:"
                if trimmed.starts_with("- test_name:") {
                    // Save previous test if any
                    if let Some(test) = current_test.take() {
                        tests.push(test);
                    }

                    // Start new test
                    let test_name =
                        trimmed.strip_prefix("- test_name:").unwrap().trim().to_string();
                    current_test = Some(VerificationTest {
                        test_name,
                        file: None,
                        description: String::new(),
                        status: TestStatus::Pending,
                    });
                } else if let Some(ref mut test) = current_test {
                    // Parse additional properties for current test
                    if let Some(file) = trimmed.strip_prefix("file:") {
                        test.file = Some(file.trim().to_string());
                    } else if let Some(desc) = trimmed.strip_prefix("description:") {
                        test.description = desc.trim().to_string();
                    } else if let Some(status_str) = trimmed.strip_prefix("status:") {
                        let status = match status_str.trim().to_lowercase().as_str() {
                            "pending" => TestStatus::Pending,
                            "passing" => TestStatus::Passing,
                            "failing" => TestStatus::Failing,
                            _ => TestStatus::Pending,
                        };
                        test.status = status;
                    }
                }
            }
        }

        // Don't forget the last test
        if let Some(test) = current_test {
            tests.push(test);
        }

        tests
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests org-mode property line parsing extracts key-value pairs.
    #[test]
    fn test_parse_property_line() {
        assert_eq!(
            StatusFile::parse_property_line(":current_milestone: M1"),
            Some(("current_milestone".to_string(), "M1".to_string()))
        );

        assert_eq!(
            StatusFile::parse_property_line(":next_steps: Implement feature X"),
            Some(("next_steps".to_string(), "Implement feature X".to_string()))
        );

        assert_eq!(StatusFile::parse_property_line("not a property"), None);
    }

    /// Verifies checkbox parsing handles checked, unchecked, and non-checkbox lines.
    #[test]
    fn test_parse_checkbox() {
        let unchecked = StatusFile::parse_checkbox("- [ ] Do something");
        assert!(unchecked.is_some());
        let uc = unchecked.unwrap();
        assert_eq!(uc.description, "Do something");
        assert!(!uc.completed);

        let checked = StatusFile::parse_checkbox("- [x] Already done");
        assert!(checked.is_some());
        let c = checked.unwrap();
        assert_eq!(c.description, "Already done");
        assert!(c.completed);

        let checked_upper = StatusFile::parse_checkbox("- [X] Also done");
        assert!(checked_upper.is_some());
        let cu = checked_upper.unwrap();
        assert_eq!(cu.description, "Also done");
        assert!(cu.completed);

        assert!(StatusFile::parse_checkbox("not a checkbox").is_none());
    }

    /// Tests parsing a complete status file with milestones and verification.
    #[test]
    fn test_parse_simple_status_file() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :current_milestone: M0
  :next_steps: Implement basic features
  :last_updated: 2026-01-16
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test the parser
  :related_specs: None
  :END:

  This is a test status file.

* Milestones

** M0: Initial Setup
   :PROPERTIES:
   :status: in_progress
   :END:

   Setting up the project infrastructure.

*** Deliverables
    - [x] Create project structure
    - [ ] Add README.md

*** Verification
    - test_name: test_basic_setup
      file: tests/test_setup.py
      description: Verifies project structure
      status: passing
"#;

        let status_file = StatusFile::parse_from_string(content).unwrap();

        assert_eq!(status_file.title, "Test Status");
        assert_eq!(status_file.current_milestone, "M0");
        assert_eq!(
            status_file.next_steps,
            Some("Implement basic features".to_string())
        );
        assert_eq!(status_file.last_updated, Some("2026-01-16".to_string()));

        assert_eq!(status_file.milestones.len(), 1);

        let milestone = &status_file.milestones[0];
        assert_eq!(milestone.id, "M0");
        assert_eq!(milestone.title, "Initial Setup");
        assert_eq!(milestone.status, MilestoneStatus::InProgress);
        assert!(milestone.description.is_some());

        assert_eq!(milestone.deliverables.len(), 2);
        assert!(milestone.deliverables[0].completed);
        assert!(!milestone.deliverables[1].completed);

        assert_eq!(milestone.verification.len(), 1);
        let test = &milestone.verification[0];
        assert_eq!(test.test_name, "test_basic_setup");
        assert_eq!(test.file, Some("tests/test_setup.py".to_string()));
        assert_eq!(test.status, TestStatus::Passing);
    }

    /// Verifies get_current_milestone returns the milestone matching current_milestone ID.
    #[test]
    fn test_get_current_milestone() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :current_milestone: M1
  :END:

* Milestones

** M0: First Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables

** M1: Second Milestone
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Task 1
"#;

        let status_file = StatusFile::parse_from_string(content).unwrap();
        let current = status_file.get_current_milestone().unwrap();

        assert_eq!(current.id, "M1");
        assert_eq!(current.title, "Second Milestone");
        assert_eq!(current.status, MilestoneStatus::InProgress);
    }

    /// Tests parsing status files with multiple milestones and mixed statuses.
    #[test]
    fn test_parse_multiple_milestones() {
        let content = r#"#+TITLE: Multi-Milestone Project

* Document
  :PROPERTIES:
  :current_milestone: M1
  :next_steps: Implement features
  :last_updated: 2026-01-16
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a test project
  :related_specs: None
  :END:

* Milestones

** M0: Setup
   :PROPERTIES:
   :status: completed
   :END:

   Initial project setup.

*** Deliverables
    - [x] Create repo
    - [x] Add README

*** Verification
    - test_name: test_repo_exists
      file: tests/test_setup.py
      description: Verify repo was created
      status: passing

** M1: Core Features
   :PROPERTIES:
   :status: in_progress
   :END:

   Implement core functionality.

*** Deliverables
    - [x] Feature A
    - [ ] Feature B
    - [ ] Feature C

*** Verification
    - test_name: test_feature_a
      file: tests/test_core.py
      description: Test feature A
      status: passing

    - test_name: test_feature_b
      description: Test feature B
      status: pending

** M2: Polish
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Add documentation
    - [ ] Improve error handling

*** Verification
"#;

        let status_file = StatusFile::parse_from_string(content).unwrap();

        assert_eq!(status_file.title, "Multi-Milestone Project");
        assert_eq!(status_file.current_milestone, "M1");
        assert_eq!(
            status_file.next_steps,
            Some("Implement features".to_string())
        );
        assert_eq!(status_file.last_updated, Some("2026-01-16".to_string()));

        assert_eq!(status_file.milestones.len(), 3);

        // Check M0
        let m0 = &status_file.milestones[0];
        assert_eq!(m0.id, "M0");
        assert_eq!(m0.title, "Setup");
        assert_eq!(m0.status, MilestoneStatus::Completed);
        assert_eq!(m0.deliverables.len(), 2);
        assert!(m0.deliverables[0].completed);
        assert!(m0.deliverables[1].completed);
        assert_eq!(m0.verification.len(), 1);

        // Check M1
        let m1 = &status_file.milestones[1];
        assert_eq!(m1.id, "M1");
        assert_eq!(m1.title, "Core Features");
        assert_eq!(m1.status, MilestoneStatus::InProgress);
        assert_eq!(m1.deliverables.len(), 3);
        assert!(m1.deliverables[0].completed);
        assert!(!m1.deliverables[1].completed);
        assert!(!m1.deliverables[2].completed);
        assert_eq!(m1.verification.len(), 2);
        assert_eq!(m1.verification[0].status, TestStatus::Passing);
        assert_eq!(m1.verification[1].status, TestStatus::Pending);

        // Check M2
        let m2 = &status_file.milestones[2];
        assert_eq!(m2.id, "M2");
        assert_eq!(m2.title, "Polish");
        assert_eq!(m2.status, MilestoneStatus::Planned);
        assert_eq!(m2.deliverables.len(), 2);
        assert_eq!(m2.verification.len(), 0);

        // Check current milestone
        let current = status_file.get_current_milestone().unwrap();
        assert_eq!(current.id, "M1");
    }

    /// Verifies parsing verification entries with all fields and status variants.
    #[test]
    fn test_parse_verification_with_all_fields() {
        let content = r#"#+TITLE: Test

* Document
  :PROPERTIES:
  :current_milestone: M0
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables

*** Verification
    - test_name: test_complete_with_file
      file: tests/test.py
      description: A test with all fields
      status: passing

    - test_name: test_pending_no_file
      description: A pending test without file
      status: pending

    - test_name: test_failing
      file: tests/failing.py
      description: A failing test
      status: failing
"#;

        let status_file = StatusFile::parse_from_string(content).unwrap();
        let m0 = &status_file.milestones[0];

        assert_eq!(m0.verification.len(), 3);

        let v0 = &m0.verification[0];
        assert_eq!(v0.test_name, "test_complete_with_file");
        assert_eq!(v0.file, Some("tests/test.py".to_string()));
        assert_eq!(v0.description, "A test with all fields");
        assert_eq!(v0.status, TestStatus::Passing);

        let v1 = &m0.verification[1];
        assert_eq!(v1.test_name, "test_pending_no_file");
        assert_eq!(v1.file, None);
        assert_eq!(v1.description, "A pending test without file");
        assert_eq!(v1.status, TestStatus::Pending);

        let v2 = &m0.verification[2];
        assert_eq!(v2.test_name, "test_failing");
        assert_eq!(v2.file, Some("tests/failing.py".to_string()));
        assert_eq!(v2.description, "A failing test");
        assert_eq!(v2.status, TestStatus::Failing);
    }
}
