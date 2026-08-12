// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authoritative-Requirements & Provenance (AR M0) — spec-generation emit side.
//!
//! These tests pin the *production population* of the files the Manager reads:
//! the Tier-1 `Authoritative-Requirements.md` and the `:origin:` provenance on
//! generated features. Determinism is achieved by driving the exact code paths
//! `ah research` / `ah spec` use (`parse_features`, `Feature::to_org`, the
//! authoritative-requirements emitter) with *scripted LLM responses* — the same
//! JSON a provider would return — instead of a live provider. The only mocked
//! boundary is the LLM.
//!
//! The emitted files are then validated against the *real* Manager-side reader
//! (`ah_manager_agent::decision::AuthoritativeRequirements::read`, MDM M0), so
//! the emitter and reader are proven to agree on filename, location, and the
//! `:origin: developer` format.

use ah_cli::research_cmd::{
    authoritative_proposals, confirm_authoritative_proposals, developer_feature_refs,
    parse_features,
};
use ah_cli::spec_authoritative::{
    AUTHORITATIVE_REQUIREMENTS_FILE, FeatureOrigin, read_catalog_provenance,
    spec_root_for_features_dir, write_authoritative_requirements,
};
use ah_manager_agent::decision::AuthoritativeRequirements;
use std::fs;

/// A scripted LLM feature-discovery response: the developer described an
/// offline-first note app; the agent enumerated table-stakes/infra features and
/// flagged one as an authoritative proposal.
const SCRIPTED_FEATURE_RESPONSE: &str = r#"Here is the catalog:

```json
[
  {
    "name": "Offline First Sync",
    "description": "Notes are editable offline and reconcile on reconnect.",
    "priority": "P1",
    "complexity": "high",
    "depends_on": [],
    "acceptance_criteria": ["Edits persist offline", "Edits reconcile on reconnect"],
    "origin": "developer"
  },
  {
    "name": "Full Text Search",
    "description": "Search across all notes. Table-stakes for a note app.",
    "priority": "P2",
    "complexity": "medium",
    "depends_on": [],
    "acceptance_criteria": ["Query returns matching notes"],
    "origin": "agent"
  },
  {
    "name": "Audit Log",
    "description": "Records who changed what; agent believes this is authoritative.",
    "priority": "P3",
    "complexity": "medium",
    "depends_on": [],
    "acceptance_criteria": ["Every edit is attributed"],
    "origin": "agent",
    "authoritative_proposal": true
  }
]
```
"#;

const DEVELOPER_DESCRIPTION: &str =
    "Build a note-taking app that is offline-first and syncs across devices.";

/// Write the parsed feature catalog to a `features/` dir, exactly as
/// `ah research` does.
fn write_catalog(features_dir: &std::path::Path, features: &[ah_cli::research_cmd::Feature]) {
    fs::create_dir_all(features_dir).unwrap();
    for f in features {
        fs::write(features_dir.join(f.filename()), f.to_org()).unwrap();
    }
}

/// AR M0 verification test `test_feature_origin_provenance_set`.
///
/// Generated features carry `:origin: developer|agent`; the developer-stated
/// feature is developer-origin and the agent-discovered ones are agent-origin,
/// exactly as the Manager reader parses them.
#[test]
fn test_feature_origin_provenance_set() {
    let features = parse_features(SCRIPTED_FEATURE_RESPONSE).unwrap();
    assert_eq!(features.len(), 3);

    assert_eq!(features[0].origin(), FeatureOrigin::Developer);
    assert_eq!(features[1].origin(), FeatureOrigin::Agent);
    assert_eq!(features[2].origin(), FeatureOrigin::Agent);

    let tmp = tempfile::tempdir().unwrap();
    let features_dir = tmp.path().join("features");
    write_catalog(&features_dir, &features);

    // The developer feature carries `:origin: developer` in its .org file.
    let dev_org = fs::read_to_string(features_dir.join("offline-first-sync.org")).unwrap();
    assert!(
        dev_org.contains(":origin: developer"),
        "dev org:\n{dev_org}"
    );
    let agent_org = fs::read_to_string(features_dir.join("full-text-search.org")).unwrap();
    assert!(
        agent_org.contains(":origin: agent"),
        "agent org:\n{agent_org}"
    );

    // The Manager-side reader (MDM M0) picks up ONLY the developer-origin
    // feature from the spec root — proving emitter/reader agreement.
    let ar = AuthoritativeRequirements::read(tmp.path()).unwrap();
    let titles: Vec<_> = ar.developer_features.iter().filter_map(|f| f.title.clone()).collect();
    assert_eq!(titles, vec!["Offline First Sync".to_string()]);
}

/// AR M0 verification test `test_agent_additions_marked_proposed_until_confirmed`.
///
/// Agent-proposed additions to the authoritative set are NOT marked
/// developer-origin until the developer confirms.
#[test]
fn test_agent_additions_marked_proposed_until_confirmed() {
    let mut features = parse_features(SCRIPTED_FEATURE_RESPONSE).unwrap();

    // Before confirmation: the audit-log proposal is agent-origin, flagged as a
    // proposal, and appears in the proposals list — not the developer set.
    let audit = features.iter().find(|f| f.basename() == "audit-log").unwrap();
    assert_eq!(audit.origin(), FeatureOrigin::Agent);
    assert!(audit.is_authoritative_proposal());
    assert_eq!(developer_feature_refs(&features).len(), 1); // only Offline First Sync
    assert_eq!(authoritative_proposals(&features).len(), 1); // Audit Log

    // Its .org file must NOT claim developer origin.
    let tmp = tempfile::tempdir().unwrap();
    let features_dir = tmp.path().join("features");
    write_catalog(&features_dir, &features);
    let audit_org = fs::read_to_string(features_dir.join("audit-log.org")).unwrap();
    assert!(audit_org.contains(":origin: agent"));
    assert!(audit_org.contains(":authoritative_proposal: true"));
    assert!(!audit_org.contains(":origin: developer"));

    // The Manager reader sees only the one genuine developer feature — the
    // proposal is NOT silently elevated.
    let ar_before = AuthoritativeRequirements::read(tmp.path()).unwrap();
    assert_eq!(ar_before.developer_features.len(), 1);

    // After the developer confirms the proposal, it becomes developer-origin.
    confirm_authoritative_proposals(&mut features, &["audit-log".to_string()]);
    let audit = features.iter().find(|f| f.basename() == "audit-log").unwrap();
    assert_eq!(audit.origin(), FeatureOrigin::Developer);
    assert!(!audit.is_authoritative_proposal());

    // Re-emit and confirm the reader now sees two developer features.
    let tmp2 = tempfile::tempdir().unwrap();
    let features_dir2 = tmp2.path().join("features");
    write_catalog(&features_dir2, &features);
    let ar_after = AuthoritativeRequirements::read(tmp2.path()).unwrap();
    assert_eq!(ar_after.developer_features.len(), 2);
}

/// AR M0 verification test `e2e_spec_process_emits_authoritative_requirements`.
///
/// Driving the spec process (feature discovery + spec emit) on a developer
/// description with a scripted LLM response produces `Authoritative-Requirements.md`
/// populated from the developer's intent, distinct from the agent-generated
/// PRD, and readable by the Manager at the spec root.
#[test]
fn e2e_spec_process_emits_authoritative_requirements() {
    // --- `ah research` step: parse the scripted response, write the catalog,
    // then emit Authoritative-Requirements.md at the spec root. ---
    let features = parse_features(SCRIPTED_FEATURE_RESPONSE).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let spec_root = tmp.path().join("MyNoteApp");
    let features_dir = spec_root.join("features");
    write_catalog(&features_dir, &features);
    assert_eq!(spec_root_for_features_dir(&features_dir), spec_root);

    // Provenance is read back from the on-disk catalog (as `ah spec
    // --from-features` does), then the AR doc is emitted at the spec root.
    let (dev_features, proposals) = read_catalog_provenance(&features_dir).unwrap();
    assert_eq!(dev_features.len(), 1);
    assert_eq!(proposals.len(), 1);
    let ar_path = write_authoritative_requirements(
        &spec_root,
        DEVELOPER_DESCRIPTION,
        &dev_features,
        &proposals,
    )
    .unwrap();
    assert_eq!(
        ar_path.file_name().unwrap(),
        AUTHORITATIVE_REQUIREMENTS_FILE
    );

    // Simulate the agent-generated PRD (agent-decided, revisable). It must NOT
    // be confused with the authoritative requirements.
    fs::write(
        spec_root.join("PRD.md"),
        "# Product Requirements Document\n\nThe agent inferred many table-stakes features here.\n",
    )
    .unwrap();

    // --- Verification via the real Manager reader (MDM M0). ---
    let ar = AuthoritativeRequirements::read(&spec_root).unwrap();
    assert!(ar.is_populated(), "spec root should be populated");

    let md = ar.authoritative_requirements_md.as_deref().expect("AR md present");
    // Populated from the developer's own words (verbatim), not agent inference.
    assert!(
        md.contains(DEVELOPER_DESCRIPTION),
        "AR md should quote the developer:\n{md}"
    );
    // Developer-stated feature is present as authoritative.
    assert!(md.contains("Offline First Sync"));
    // Agent proposal is present but explicitly NOT yet authoritative.
    assert!(md.contains("pending developer confirmation"));
    assert!(md.contains("Audit Log"));

    // Distinct from the agent-generated PRD.
    let prd = fs::read_to_string(spec_root.join("PRD.md")).unwrap();
    assert_ne!(md, prd);
    assert!(!md.contains("The agent inferred many table-stakes features here."));

    // The reader collects only the developer-origin feature, not the agent ones.
    assert_eq!(ar.developer_features.len(), 1);
    assert_eq!(
        ar.developer_features[0].title.as_deref(),
        Some("Offline First Sync")
    );
}
