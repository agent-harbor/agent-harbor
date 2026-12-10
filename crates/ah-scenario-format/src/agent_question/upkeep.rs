// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **automated capability-model upkeep** orchestration (Agent-Capability-Model
//! **CM3**).
//!
//! The capability model ([`super::capabilities`] + [`super::modes`]) is authored
//! by hand and validated against captured fixtures. As agents ship new versions,
//! the model must be kept current. CM3 automates the loop:
//!
//! 1. **Version detection** — a scheduled CI job observes upstream release feeds
//!    (GitHub releases / npm / nixpkgs / the manifest pins) and produces the set
//!    of `(agent, version)` pairs currently available. [`detect_new_versions`]
//!    diffs that against the versions the model already describes and emits a
//!    [`TrackingRecord`] for each genuinely new one.
//! 2. **Automated tests** — for each tracking record the CI runner captures the
//!    request fixtures, runs the real-agent question matrices + native-TUI
//!    recognizers + mode-entry smoke checks, the screen-facts check and the
//!    configuration-facet check ([`super::config_facet::config_facet_diff`]),
//!    and summarizes them into an [`UpkeepTestReport`] (with a human-readable
//!    capability-facet diff).
//! 3. **Agent-driven proposal** — [`propose_model_update`] turns a detected change
//!    into a [`Proposal`] the CI runner hands to an Agent Harbor coding-agent task,
//!    which drafts the capability-model edit as a reviewed PR with cited evidence.
//! 4. **Landing gate** — [`landing_gate`] permits a proposal to land ONLY when the
//!    fixture-validation test passes, the affected matrices/recognizers pass (or an
//!    expected diff is explicitly acknowledged), AND a human has approved the PR.
//!
//! This module is the pure, deterministic orchestration core — the CI runner
//! injects the real observed-version feed and the real test outcomes; the tests
//! here inject simulated ones. Nothing here launches a process or hits the
//! network; the `.github/workflows/capability-model-upkeep.yml` workflow wires the
//! real feeds and test invocations into these functions.

use super::capabilities::QuestionAgent;
use super::config_facet::ConfigFacetDiff;
use super::modes::modes_for;

/// A newly-observed `(agent, version)` the capability model does not yet
/// describe — the unit the upkeep loop tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackingRecord {
    /// The agent whose new version was observed.
    pub agent: QuestionAgent,
    /// The newly-observed version string (matching the fixture-directory naming).
    pub version: String,
}

/// Detect `(agent, version)` pairs observed upstream that the model does not yet
/// describe. `observed` is the set produced by the version-detection job;
/// `known` answers "which versions does the model already describe for this
/// agent" (in production, the union of the agent's fixture directories + the
/// registry/mode version scopes; in tests, an injected set).
pub fn detect_new_versions(
    observed: &[(QuestionAgent, String)],
    known: &dyn Fn(QuestionAgent) -> Vec<String>,
) -> Vec<TrackingRecord> {
    let mut out = Vec::new();
    for (agent, version) in observed {
        let known_versions = known(*agent);
        if !known_versions.iter().any(|v| v == version) {
            out.push(TrackingRecord {
                agent: *agent,
                version: version.clone(),
            });
        }
    }
    out
}

/// The summarized outcome of running the automated tests on a new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpkeepTestReport {
    /// Whether the fixture-validation test passes against the newly-captured
    /// fixtures (the load-bearing consistency gate).
    pub fixture_validation_pass: bool,
    /// Whether the native-TUI recognizer verdict test passes for the agent.
    pub recognizer_pass: bool,
    /// Whether the real-agent question matrices pass (or tracked-skip cleanly).
    pub matrices_pass: bool,
    /// Human-readable capability-facet changes detected vs the current model
    /// (empty = no facet change; a pure new-version-scope addition).
    pub facet_diff: Vec<String>,
    /// The configuration-facet check's differences
    /// ([`super::config_facet::config_facet_diff`], SAC-AREQ5): each is a
    /// facet-diff line and an edit the proposal makes to the facet.
    pub config_facet_diff: Vec<ConfigFacetDiff>,
}

impl UpkeepTestReport {
    /// Whether the automated tests are all green (a landable baseline before the
    /// human-review + expected-diff considerations).
    pub fn all_green(&self) -> bool {
        self.fixture_validation_pass && self.recognizer_pass && self.matrices_pass
    }
}

/// A proposed capability-model update — the intent the CI runner hands to an
/// Agent Harbor coding-agent task to draft as a reviewed PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// The tracking record that triggered the proposal.
    pub record: TrackingRecord,
    /// The cited evidence the drafting agent must reference (fixture paths,
    /// recognizer verdicts, facet-diff lines).
    pub evidence: Vec<String>,
    /// The configuration-facet records the proposal edits, one per
    /// configuration-facet difference
    /// ([`ConfigFacetDiff::proposed_edit`]).
    pub facet_edits: Vec<String>,
}

/// Turn a detected change into a [`Proposal`] the coding-agent task will draft.
///
/// A proposal is raised whenever a new `(agent, version)` is detected — even when
/// the automated tests are all green (a green run still needs the model's version
/// scope widened to record the new version deliberately). The evidence bundle
/// always cites the fixture capture; a facet diff adds its lines.
pub fn propose_model_update(record: &TrackingRecord, report: &UpkeepTestReport) -> Proposal {
    let mut evidence = vec![format!(
        "captured fixtures: agent-requests/{}/{}/",
        record.agent.label(),
        record.version
    )];
    if report.facet_diff.is_empty() && report.config_facet_diff.is_empty() {
        evidence.push("no capability-facet change detected; widen the version scope".to_string());
    } else {
        evidence.push("capability-facet diff:".to_string());
        evidence.extend(report.facet_diff.iter().cloned());
        evidence.extend(report.config_facet_diff.iter().map(ToString::to_string));
    }
    // Step (c) edits the configuration facet: one record per difference.
    let facet_edits = report.config_facet_diff.iter().map(ConfigFacetDiff::proposed_edit).collect();
    Proposal {
        record: record.clone(),
        evidence,
        facet_edits,
    }
}

/// The landing-gate decision for a proposed model update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// The proposal may land.
    Land,
    /// The proposal is blocked; `reason` is the specific, actionable cause.
    Block {
        /// Why the proposal is blocked.
        reason: String,
    },
}

impl GateDecision {
    /// Whether the proposal may land.
    pub fn is_land(&self) -> bool {
        matches!(self, GateDecision::Land)
    }
}

/// The landing gate: a proposal lands ONLY when
/// 1. the fixture-validation test passes against the newly-captured fixtures,
/// 2. the affected matrices AND native-TUI recognizers pass, OR any expected
///    behavioral diff is explicitly acknowledged (`expected_diff_ack`), and
/// 3. a human has approved the PR (`human_approved`).
///
/// Otherwise it is BLOCKED with a specific reason. Fixture drift is a HARD block
/// that no acknowledgement can override — the model must never land inconsistent
/// with the captured ground truth.
pub fn landing_gate(
    _proposal: &Proposal,
    report: &UpkeepTestReport,
    human_approved: bool,
    expected_diff_ack: bool,
) -> GateDecision {
    if !report.fixture_validation_pass {
        return GateDecision::Block {
            reason: "fixture-validation test fails against the newly-captured fixtures; the \
                     model would be inconsistent with the captured ground truth"
                .to_string(),
        };
    }
    if !report.recognizer_pass && !expected_diff_ack {
        return GateDecision::Block {
            reason: "native-TUI recognizer verdict changed and the diff was not acknowledged"
                .to_string(),
        };
    }
    if !report.matrices_pass && !expected_diff_ack {
        return GateDecision::Block {
            reason: "the affected real-agent matrices regressed and the diff was not acknowledged"
                .to_string(),
        };
    }
    if !human_approved {
        return GateDecision::Block {
            reason: "awaiting human review of the proposed capability-model PR".to_string(),
        };
    }
    GateDecision::Land
}

/// The default "known versions" oracle used in production: the versions the
/// mode-aware model describes for an agent via its mode descriptors' version
/// scopes. `Any`-scoped descriptors match every version, so an agent whose model
/// is version-independent reports no new versions (nothing to track) — the CI
/// runner supplements this with the agent's captured fixture directories.
pub fn model_known_versions(agent: QuestionAgent, candidate_versions: &[String]) -> Vec<String> {
    use super::capabilities::VersionScope;
    // If any mode descriptor is Any-scoped, every candidate is already covered.
    let any_scoped = modes_for(agent, None).any(|d| matches!(d.versions, VersionScope::Any));
    if any_scoped {
        return candidate_versions.to_vec();
    }
    candidate_versions
        .iter()
        .filter(|v| modes_for(agent, Some(v)).next().is_some())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn green_report() -> UpkeepTestReport {
        UpkeepTestReport {
            fixture_validation_pass: true,
            recognizer_pass: true,
            matrices_pass: true,
            facet_diff: Vec::new(),
            config_facet_diff: Vec::new(),
        }
    }

    /// CM3 verification: a simulated new (agent, version) triggers version
    /// detection, runs the automated tests, and launches the agent-driven
    /// model-update proposal.
    #[test]
    fn e2e_capability_upkeep_new_version_triggers_test_and_proposal() {
        // The model already knows Codex 0.128.0; upstream now ships 0.200.0.
        let known = |agent: QuestionAgent| -> Vec<String> {
            match agent {
                QuestionAgent::Codex => vec!["0.128.0".to_string()],
                _ => Vec::new(),
            }
        };
        let observed = vec![
            (QuestionAgent::Codex, "0.128.0".to_string()), // already known
            (QuestionAgent::Codex, "0.200.0".to_string()), // NEW
        ];

        let records = detect_new_versions(&observed, &known);
        assert_eq!(records.len(), 1, "only the new version is tracked");
        assert_eq!(records[0].version, "0.200.0");

        // The CI runner runs the automated tests → a report (simulated green here,
        // with a facet diff: the new version exposes a new mode-entry mechanism).
        let mut report = green_report();
        report.facet_diff = vec!["plan mode entry: launch flag → /plan slash command".to_string()];

        // The agent-driven proposal is launched with cited evidence.
        let proposal = propose_model_update(&records[0], &report);
        assert_eq!(proposal.record, records[0]);
        assert!(
            proposal.evidence.iter().any(|e| e.contains("0.200.0")),
            "proposal cites the captured fixture for the new version"
        );
        assert!(
            proposal.evidence.iter().any(|e| e.contains("/plan")),
            "proposal carries the facet-diff evidence"
        );
    }

    /// CM3 verification: the landing gate blocks a proposed model update when the
    /// fixture-validation test still fails against the newly-captured fixtures.
    #[test]
    fn test_capability_upkeep_gate_blocks_on_fixture_drift() {
        let record = TrackingRecord {
            agent: QuestionAgent::Codex,
            version: "0.200.0".to_string(),
        };
        let mut report = green_report();
        report.fixture_validation_pass = false; // drift

        let proposal = propose_model_update(&record, &report);
        // Even with human approval and an acknowledged diff, fixture drift is a
        // hard block.
        let decision = landing_gate(&proposal, &report, true, true);
        match decision {
            GateDecision::Block { reason } => {
                assert!(
                    reason.contains("fixture"),
                    "block cites fixture drift: {reason}"
                )
            }
            GateDecision::Land => panic!("must NOT land while the fixture-validation test fails"),
        }

        // With fixtures consistent, matrices green, and human approval → lands.
        let ok = green_report();
        assert!(landing_gate(&proposal, &ok, true, false).is_land());

        // Green tests but no human review yet → blocked awaiting review.
        assert!(!landing_gate(&proposal, &ok, false, false).is_land());
    }

    #[test]
    fn detect_new_versions_skips_known() {
        let known = |_a: QuestionAgent| vec!["1.0".to_string(), "2.0".to_string()];
        let observed = vec![
            (QuestionAgent::Claude, "1.0".to_string()),
            (QuestionAgent::Claude, "2.0".to_string()),
        ];
        assert!(detect_new_versions(&observed, &known).is_empty());
    }
}
