// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the seeded workspace fixture (M7).
//!
//! Verifies that the fixture directory at `fixtures/seeded-workspace/` contains
//! all expected files with correct structure and content. This fixture is copied
//! into a temp workspace by the ultimate E2E test (M10).

use std::path::PathBuf;

/// Return the path to the seeded workspace fixture.
fn fixture_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("fixtures/seeded-workspace")
}

/// Verify the complete directory structure of the seeded workspace fixture.
#[test]
fn test_seeded_workspace_structure() {
    let root = fixture_dir();

    // Top-level directories and files
    assert!(root.exists(), "Fixture root must exist: {}", root.display());

    let expected_files: Vec<&str> = vec![
        ".ah/memory/preferences.md",
        ".ah/memory/decisions.md",
        "specs/Public/Feature-Spec.md",
        "Feature.milestones.org",
        "src/.gitkeep",
        "tests/.gitkeep",
    ];

    for rel_path in &expected_files {
        let full_path = root.join(rel_path);
        assert!(
            full_path.exists(),
            "Expected file missing: {} (looked at {})",
            rel_path,
            full_path.display()
        );
    }

    let expected_dirs: Vec<&str> =
        vec![".ah", ".ah/memory", "specs", "specs/Public", "src", "tests"];

    for rel_dir in &expected_dirs {
        let full_path = root.join(rel_dir);
        assert!(
            full_path.is_dir(),
            "Expected directory missing: {} (looked at {})",
            rel_dir,
            full_path.display()
        );
    }
}

/// Verify Feature.milestones.org parses correctly and has expected structure.
#[test]
fn test_milestone_file_parses() {
    let milestone_path = fixture_dir().join("Feature.milestones.org");
    let content =
        std::fs::read_to_string(&milestone_path).expect("Failed to read Feature.milestones.org");

    // Title
    assert!(
        content.contains("#+TITLE: Greeting and Farewell Feature Milestones"),
        "Milestone file must have correct #+TITLE"
    );

    // Document section with required properties
    assert!(
        content.contains(":current_milestone: M0"),
        "Document section must declare current_milestone"
    );
    assert!(
        content.contains(":status: active"),
        "Document section must have active status"
    );
    assert!(
        content.contains(":next_steps:"),
        "Document section must have next_steps"
    );
    assert!(
        content.contains(":last_updated:"),
        "Document section must have last_updated"
    );

    // Introduction section with initiative_goals
    assert!(
        content.contains(":initiative_goals:"),
        "Introduction section must have initiative_goals"
    );
    assert!(
        content.contains(":related_specs:"),
        "Introduction section must have related_specs"
    );

    // Milestone sections
    assert!(
        content.contains("** M0: Greeting Module"),
        "Must contain M0 milestone"
    );
    assert!(
        content.contains("** M1: Farewell Module"),
        "Must contain M1 milestone"
    );

    // Each milestone has Deliverables and Verification subsections
    let m0_idx = content.find("** M0:").expect("M0 not found");
    let m1_idx = content.find("** M1:").expect("M1 not found");

    let m0_section = &content[m0_idx..m1_idx];
    assert!(
        m0_section.contains("*** Deliverables"),
        "M0 must have Deliverables subsection"
    );
    assert!(
        m0_section.contains("*** Verification"),
        "M0 must have Verification subsection"
    );
    assert!(
        m0_section.contains("- [ ]"),
        "M0 Deliverables must have unchecked items"
    );
    assert!(
        m0_section.contains("test_name:"),
        "M0 Verification must have test_name entries"
    );

    let m1_section = &content[m1_idx..];
    assert!(
        m1_section.contains("*** Deliverables"),
        "M1 must have Deliverables subsection"
    );
    assert!(
        m1_section.contains("*** Verification"),
        "M1 must have Verification subsection"
    );

    // No #+PROPERTY: lines (must use :PROPERTIES: blocks)
    for line in content.lines() {
        assert!(
            !line.starts_with("#+PROPERTY:"),
            "Must not use #+PROPERTY: syntax, found: {}",
            line
        );
    }
}

/// Verify memory files exist and have meaningful content.
#[test]
fn test_memory_files_have_content() {
    let root = fixture_dir();

    // preferences.md
    let preferences = std::fs::read_to_string(root.join(".ah/memory/preferences.md"))
        .expect("Failed to read preferences.md");
    assert!(
        preferences.contains("# User Preferences"),
        "preferences.md must have header"
    );
    assert!(
        preferences.contains("Prefer minimal dependencies"),
        "preferences.md must list preferences"
    );
    // Must have at least 3 preference items
    let pref_count = preferences.lines().filter(|l| l.starts_with("- ")).count();
    assert!(
        pref_count >= 3,
        "preferences.md should have at least 3 items, found {}",
        pref_count
    );

    // decisions.md
    let decisions = std::fs::read_to_string(root.join(".ah/memory/decisions.md"))
        .expect("Failed to read decisions.md");
    assert!(
        decisions.contains("# Architecture Decisions"),
        "decisions.md must have header"
    );
    assert!(
        decisions.contains("Storage Backend"),
        "decisions.md must document storage decision"
    );
    assert!(
        decisions.contains("Module Structure"),
        "decisions.md must document module structure decision"
    );
    // Each decision should have Decision:, Reasoning:, and Alternative considered:
    assert!(
        decisions.contains("Decision:"),
        "decisions.md entries must have Decision: field"
    );
    assert!(
        decisions.contains("Reasoning:"),
        "decisions.md entries must have Reasoning: field"
    );
}

/// Verify the feature spec has correct front matter and content.
#[test]
fn test_feature_spec_content() {
    let spec = std::fs::read_to_string(fixture_dir().join("specs/Public/Feature-Spec.md"))
        .expect("Failed to read Feature-Spec.md");

    // YAML front matter
    assert!(
        spec.starts_with("---"),
        "Spec must start with YAML front matter"
    );
    assert!(
        spec.contains("title: Greeting and Farewell Features"),
        "Spec must have correct title in front matter"
    );
    assert!(
        spec.contains("status: Draft"),
        "Spec must have status in front matter"
    );

    // Requirements section
    assert!(
        spec.contains("## Requirements"),
        "Spec must have Requirements section"
    );
    assert!(
        spec.contains("greet(name: str) -> str"),
        "Spec must describe greet function signature"
    );
    assert!(
        spec.contains("farewell(name: str) -> str"),
        "Spec must describe farewell function signature"
    );

    // Non-Goals section
    assert!(
        spec.contains("## Non-Goals"),
        "Spec must have Non-Goals section"
    );
}

/// Verify the milestone file references the spec correctly.
#[test]
fn test_milestone_references_spec() {
    let milestone_content = std::fs::read_to_string(fixture_dir().join("Feature.milestones.org"))
        .expect("Failed to read Feature.milestones.org");

    // The related_specs property should reference the Feature-Spec.md file
    assert!(
        milestone_content.contains("Feature-Spec.md"),
        "Milestone file must reference Feature-Spec.md"
    );

    // The referenced spec must actually exist
    let spec_path = fixture_dir().join("specs/Public/Feature-Spec.md");
    assert!(
        spec_path.exists(),
        "Referenced spec must exist at {}",
        spec_path.display()
    );
}
