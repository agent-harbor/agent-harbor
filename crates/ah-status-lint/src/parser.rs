// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for Org-mode status files.
//!
//! This module provides a lightweight parser for the subset of Org-mode syntax
//! used in Agent Harbor status files. It extracts:
//!
//! - Document title (`#+TITLE:`)
//! - Sections (headlines with `*`, `**`, `***`)
//! - Property drawers (`:PROPERTIES:` blocks)
//! - Verification entries (YAML-like list items)
//! - File paths in Key Source Files sections

use anyhow::{Context, Result};
use regex::Regex;
use std::collections::HashMap;
use std::path::Path;

/// A parsed status file.
#[derive(Debug)]
pub struct StatusFile {
    /// Document title from `#+TITLE:`
    pub title: Option<String>,

    /// Line number of the title
    pub title_line: Option<usize>,

    /// Any `#+PROPERTY:` lines found (these are errors - should use :PROPERTIES: blocks)
    pub inline_properties: Vec<InlineProperty>,

    /// Top-level sections (`*`)
    pub sections: Vec<Section>,

    /// Raw content lines for additional analysis
    #[allow(dead_code)]
    pub lines: Vec<String>,
}

/// An inline property (#+PROPERTY: syntax) - these are errors in our format.
#[derive(Debug)]
pub struct InlineProperty {
    pub name: String,
    #[allow(dead_code)]
    pub value: String,
    pub line: usize,
}

/// A section in the document.
#[derive(Debug)]
pub struct Section {
    /// Section level (1 = `*`, 2 = `**`, etc.)
    #[allow(dead_code)]
    pub level: usize,

    /// Section title (text after the stars)
    pub title: String,

    /// Line number where section starts
    pub line: usize,

    /// Properties from :PROPERTIES: drawer
    pub properties: HashMap<String, PropertyValue>,

    /// Subsections
    pub subsections: Vec<Section>,

    /// Content lines (between header and first subsection or property drawer)
    #[allow(dead_code)]
    pub content: Vec<ContentLine>,

    /// Verification entries (if this is a Verification section)
    pub verification_entries: Vec<VerificationEntry>,

    /// File paths (if this is a Key Source Files section)
    pub file_paths: Vec<FilePath>,
}

/// A property value with its line number.
#[derive(Debug, Clone)]
pub struct PropertyValue {
    pub value: String,
    pub line: usize,
}

/// A line of content with its line number.
#[derive(Debug)]
pub struct ContentLine {
    pub text: String,
    pub line: usize,
}

/// A verification entry parsed from a Verification section.
#[derive(Debug)]
pub struct VerificationEntry {
    pub test_name: Option<String>,
    pub file: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub start_line: usize,
}

/// A file path entry from Key Source Files section.
#[derive(Debug)]
pub struct FilePath {
    pub path: String,
    #[allow(dead_code)]
    pub description: Option<String>,
    pub line: usize,
}

impl StatusFile {
    /// Parse a status file from its content.
    pub fn parse(content: &str, _path: &Path) -> Result<Self> {
        let lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();

        let title_re = Regex::new(r"^#\+TITLE:\s*(.+)$").unwrap();
        let property_re = Regex::new(r"^#\+PROPERTY:\s*(\S+)\s+(.*)$").unwrap();
        let section_re = Regex::new(r"^(\*+)\s+(.+)$").unwrap();

        let mut title = None;
        let mut title_line = None;
        let mut inline_properties = Vec::new();
        let mut sections = Vec::new();

        // First pass: find title and inline properties
        for (i, line) in lines.iter().enumerate() {
            let line_num = i + 1;

            if let Some(caps) = title_re.captures(line) {
                title = Some(caps[1].to_string());
                title_line = Some(line_num);
            }

            if let Some(caps) = property_re.captures(line) {
                // Check if we're inside a code block
                if !is_in_code_block(&lines, i) {
                    inline_properties.push(InlineProperty {
                        name: caps[1].to_string(),
                        value: caps[2].to_string(),
                        line: line_num,
                    });
                }
            }
        }

        // Second pass: parse sections
        let mut i = 0;
        while i < lines.len() {
            if let Some(caps) = section_re.captures(&lines[i]) {
                let level = caps[1].len();
                if level == 1 {
                    let (section, new_i) = parse_section(&lines, i, level)?;
                    sections.push(section);
                    i = new_i;
                    continue;
                }
            }
            i += 1;
        }

        Ok(StatusFile {
            title,
            title_line,
            inline_properties,
            sections,
            lines,
        })
    }

    /// Find a top-level section by title prefix.
    pub fn find_section(&self, title_prefix: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.title.starts_with(title_prefix))
    }
}

/// Check if a line index is inside a code block.
fn is_in_code_block(lines: &[String], index: usize) -> bool {
    let mut in_block = false;
    for (i, line) in lines.iter().enumerate() {
        if i >= index {
            break;
        }
        let trimmed = line.trim().to_lowercase();
        if trimmed.starts_with("#+begin_") || trimmed.starts_with("```") {
            in_block = true;
        } else if trimmed.starts_with("#+end_") || (trimmed == "```" && in_block) {
            in_block = false;
        }
    }
    in_block
}

/// Parse a section starting at the given line index.
fn parse_section(lines: &[String], start: usize, level: usize) -> Result<(Section, usize)> {
    let section_re = Regex::new(r"^(\*+)\s+(.+)$").unwrap();
    let prop_start_re = Regex::new(r"^\s*:PROPERTIES:\s*$").unwrap();
    let prop_end_re = Regex::new(r"^\s*:END:\s*$").unwrap();
    let prop_line_re = Regex::new(r"^\s*:([^:]+):\s*(.*)$").unwrap();

    let caps = section_re.captures(&lines[start]).context("Expected section header")?;
    let title = caps[2].to_string();
    let line = start + 1;

    let mut properties = HashMap::new();
    let mut subsections = Vec::new();
    let mut content = Vec::new();
    let mut verification_entries = Vec::new();
    let mut file_paths = Vec::new();

    let mut i = start + 1;

    // Parse properties drawer if present
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if prop_start_re.is_match(trimmed) {
            i += 1;
            while i < lines.len() && !prop_end_re.is_match(lines[i].trim()) {
                if let Some(caps) = prop_line_re.captures(&lines[i]) {
                    properties.insert(
                        caps[1].to_string().to_lowercase(),
                        PropertyValue {
                            value: caps[2].to_string(),
                            line: i + 1,
                        },
                    );
                }
                i += 1;
            }
            i += 1; // Skip :END:
        }
        break;
    }

    // Parse content and subsections
    while i < lines.len() {
        if let Some(caps) = section_re.captures(&lines[i]) {
            let sub_level = caps[1].len();
            if sub_level <= level {
                // End of this section
                break;
            }
            if sub_level == level + 1 {
                let (subsection, new_i) = parse_section(lines, i, sub_level)?;
                subsections.push(subsection);
                i = new_i;
                continue;
            }
        }

        content.push(ContentLine {
            text: lines[i].clone(),
            line: i + 1,
        });
        i += 1;
    }

    // Parse verification entries if this is a Verification section
    if title.trim() == "Verification" {
        verification_entries = parse_verification_entries(&content);
    }

    // Parse file paths if this is a Key Source Files section
    if title.trim() == "Key Source Files" {
        file_paths = parse_file_paths(&content);
    }

    Ok((
        Section {
            level,
            title,
            line,
            properties,
            subsections,
            content,
            verification_entries,
            file_paths,
        },
        i,
    ))
}

/// Parse verification entries from content lines.
///
/// Format expected:
/// ```
/// - test_name: some_test
///   file: path/to/file.rs
///   description: What this tests
///   status: passing
/// ```
fn parse_verification_entries(content: &[ContentLine]) -> Vec<VerificationEntry> {
    let entry_start_re = Regex::new(r"^\s*-\s+test_name:\s*(.+)$").unwrap();
    let field_re = Regex::new(r"^\s+(\w+):\s*(.+)$").unwrap();

    let mut entries = Vec::new();
    let mut current_entry: Option<VerificationEntry> = None;

    for line in content {
        if let Some(caps) = entry_start_re.captures(&line.text) {
            // Save previous entry if any
            if let Some(entry) = current_entry.take() {
                entries.push(entry);
            }
            current_entry = Some(VerificationEntry {
                test_name: Some(caps[1].trim().to_string()),
                file: None,
                description: None,
                status: None,
                start_line: line.line,
            });
        } else if let Some(ref mut entry) = current_entry {
            if let Some(caps) = field_re.captures(&line.text) {
                let field = caps[1].to_lowercase();
                let value = caps[2].trim().to_string();
                match field.as_str() {
                    "file" => entry.file = Some(value),
                    "description" => entry.description = Some(value),
                    "status" => entry.status = Some(value),
                    _ => {}
                }
            }
        }
    }

    // Don't forget the last entry
    if let Some(entry) = current_entry {
        entries.push(entry);
    }

    entries
}

/// Parse file paths from Key Source Files content.
///
/// Format expected:
/// ```
/// - path/to/file.rs - Description of the file
/// - path/to/file.rs:123-456 - Description with line numbers
/// ```
///
/// Line number suffixes (`:123`, `:123-456`, `:123-...`) are stripped for validation.
fn parse_file_paths(content: &[ContentLine]) -> Vec<FilePath> {
    let path_re = Regex::new(r"^\s*-\s+(\S+)\s*(?:-\s*(.+))?$").unwrap();
    let line_suffix_re = Regex::new(r":\d+(-\d+|-\.\.\.)?$").unwrap();

    let mut paths = Vec::new();

    for line in content {
        if let Some(caps) = path_re.captures(&line.text) {
            // Strip line number suffixes like :123, :123-456, :123-...
            let raw_path = caps[1].to_string();
            let clean_path = line_suffix_re.replace(&raw_path, "").to_string();

            paths.push(FilePath {
                path: clean_path,
                description: caps.get(2).map(|m| m.as_str().to_string()),
                line: line.line,
            });
        }
    }

    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Verifies that parser extracts #+TITLE and its line number.
    #[test]
    fn test_parse_title() {
        let content = "#+TITLE: Test Status\n\n* Introduction\n";
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.title, Some("Test Status".to_string()));
        assert_eq!(file.title_line, Some(1));
    }

    /// Verifies that parser detects #+PROPERTY inline properties.
    #[test]
    fn test_detect_inline_properties() {
        let content = "#+TITLE: Test\n#+PROPERTY: next_steps Do something\n";
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.inline_properties.len(), 1);
        assert_eq!(file.inline_properties[0].name, "next_steps");
    }

    /// Verifies that parser ignores #+PROPERTY inside code blocks.
    #[test]
    fn test_inline_property_in_code_block_ignored() {
        let content = r#"#+TITLE: Test

```org
#+PROPERTY: next_steps This is in a code block
```
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        assert_eq!(file.inline_properties.len(), 0);
    }

    /// Verifies that parser extracts section properties from :PROPERTIES: drawer.
    #[test]
    fn test_parse_section_with_properties() {
        let content = r#"#+TITLE: Test

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :END:
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let section = file.find_section("Document").unwrap();
        assert!(section.properties.contains_key("next_steps"));
        assert_eq!(
            section.properties.get("next_steps").unwrap().value,
            "Do something"
        );
    }

    /// Verifies that parser extracts verification entries from Verification section.
    #[test]
    fn test_parse_verification_entries() {
        let content = r#"#+TITLE: Test

* Milestones

** M0: Test Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Verification
    - test_name: test_something
      file: crates/foo/src/lib.rs
      description: Tests something
      status: passing

    - test_name: test_other
      description: Tests other thing
      status: pending
"#;
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        let milestones = file.find_section("Milestones").unwrap();
        let m0 = &milestones.subsections[0];
        let verification = m0.subsections.iter().find(|s| s.title == "Verification").unwrap();

        assert_eq!(verification.verification_entries.len(), 2);
        assert_eq!(
            verification.verification_entries[0].test_name,
            Some("test_something".to_string())
        );
        assert_eq!(
            verification.verification_entries[0].file,
            Some("crates/foo/src/lib.rs".to_string())
        );
        assert_eq!(
            verification.verification_entries[0].status,
            Some("passing".to_string())
        );

        assert_eq!(verification.verification_entries[1].file, None);
        assert_eq!(
            verification.verification_entries[1].status,
            Some("pending".to_string())
        );
    }
}
