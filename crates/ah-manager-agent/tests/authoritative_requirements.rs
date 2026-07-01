// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-integration coverage for the authoritative-requirements *reading*
//! mechanism (Manager Decision-Making M0, deliverable 5).
//!
//! The Manager READS the developer's authoritative requirements from the
//! project spec files (`Authoritative-Requirements.md` + `:origin: developer`
//! features); the framework injects only the spec-root location, never the
//! goals as content. This test drives the reader against a **fixture**
//! spec-root, matching the milestone note that production population of those
//! files is the separate Authoritative-Requirements initiative's job.
//!
//! @tag manager
//! @tag manager-decision
//! @spec specs/Public/Manager-Decision-Making.milestones.org

use ah_lib_loader::AhLib;
use ah_manager_agent::decision::{
    AuthoritativeRequirements, ConsentBoundary, DecisionContext, DecisionPoint, PromptAssembler,
};

/// Build a fixture spec-root on disk mirroring the real layout:
/// `Authoritative-Requirements.md` plus `:origin: developer` / `:origin: agent`
/// feature files.
fn write_fixture_spec_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("Authoritative-Requirements.md"),
        "# Authoritative Requirements\n\n- The product MUST work offline-first.\n- Use SQLite, not Postgres.\n",
    )
    .unwrap();
    let features = root.join("features");
    std::fs::create_dir_all(&features).unwrap();
    std::fs::write(
        features.join("offline-first.org"),
        "#+TITLE: Offline-first sync\n\n* Feature\n  :PROPERTIES:\n  :status: approved\n  :origin: developer\n  :priority: P1\n  :END:\n\nSync works without a network connection.\n",
    )
    .unwrap();
    std::fs::write(
        features.join("telemetry.org"),
        "#+TITLE: Telemetry\n\n* Feature\n  :PROPERTIES:\n  :origin: agent\n  :END:\n",
    )
    .unwrap();
    dir
}

#[test]
fn manager_reads_authoritative_requirements_from_fixture_spec_root() {
    let dir = write_fixture_spec_root();
    let root = dir.path();

    let ar = AuthoritativeRequirements::read(root).expect("read spec root");
    assert!(ar.is_populated());

    // The Manager can read the MD file and the developer-origin features.
    assert!(ar.authoritative_requirements_md.as_deref().unwrap().contains("offline-first"));
    // Only the :origin: developer feature is authoritative; the agent one is
    // filtered out.
    let titles: Vec<_> = ar.developer_features.iter().filter_map(|f| f.title.clone()).collect();
    assert_eq!(titles, vec!["Offline-first sync".to_string()]);
}

#[test]
fn framework_injects_only_the_spec_root_location_not_the_goals() {
    let dir = write_fixture_spec_root();
    let spec_root = dir.path().to_string_lossy().into_owned();

    let assembler = PromptAssembler::new(AhLib::embedded());
    let dp = DecisionPoint::turn_end("Report.", vec![]);
    let ctx = DecisionContext::neutral(&spec_root);
    let assembled = assembler
        .assemble(&dp, &ctx, &ConsentBoundary::conservative())
        .expect("assemble");

    // The spec-root LOCATION is injected...
    assert!(assembled.full.contains(&spec_root));
    // ...but the authoritative-requirements CONTENT is NOT injected as text.
    assert!(
        !assembled.full.contains("Use SQLite, not Postgres"),
        "authoritative goals must be read from files, never injected as content"
    );
    assert!(!assembled.full.contains("Offline-first sync"));
}
