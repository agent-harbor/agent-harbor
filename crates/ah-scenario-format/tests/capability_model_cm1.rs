// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Capability-Model **CM1** — the mode-aware `(agent, version, mode)`
//! capability model, and the proof that re-expressing the question validity gate
//! against the mode axis preserves its behavior.
//!
//! @tag agent-question
//! @spec specs/Agent-Capability-Model.md

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::capabilities::{
    AgentMode, ModeEntryMechanism, QuestionTransport, VersionScope, capability_for,
    classify_question,
};
use ah_scenario_format::agent_question::modes::{
    ApprovalBehavior, DEFAULT_MODE, FeatureResolution, MODES, PLAN_MODE, mode_descriptor,
    mode_offers_tool, modes_for, question_available_in_mode, resolve_feature,
};
use ah_scenario_format::{ExpectedAnswer, QuestionKind, QuestionOption, QuestionSpec};

fn q(kind: QuestionKind) -> QuestionSpec {
    let options = if kind.is_choice() {
        Some(vec![
            QuestionOption {
                id: Some("a".into()),
                label: "A".into(),
                description: None,
                preview: None,
                recommended: Some(true),
            },
            QuestionOption {
                id: Some("b".into()),
                label: "B".into(),
                description: None,
                preview: None,
                recommended: None,
            },
        ])
    } else {
        None
    };
    let expected_answer = match kind {
        QuestionKind::FreeForm => ExpectedAnswer {
            text: Some("x".into()),
            ..Default::default()
        },
        QuestionKind::Confirmation => ExpectedAnswer {
            confirm: Some(true),
            ..Default::default()
        },
        _ => ExpectedAnswer {
            option_ids: Some(vec!["a".into()]),
            ..Default::default()
        },
    };
    QuestionSpec {
        id: Some("q".into()),
        prompt: "P?".into(),
        header: None,
        kind,
        placeholder: None,
        options,
        expected_answer,
    }
}

/// CM1 verification: capability lookups resolve per `(agent, version, mode)`; a
/// mode-gated tool (Codex `request_user_input` in plan) is available only in that
/// mode, and mode ids are normalized.
#[test]
fn test_capability_model_keys_on_agent_version_mode() {
    // Codex request_user_input: plan-only.
    assert!(mode_offers_tool(
        QuestionAgent::Codex,
        None,
        PLAN_MODE,
        "request_user_input"
    ));
    assert!(!mode_offers_tool(
        QuestionAgent::Codex,
        None,
        DEFAULT_MODE,
        "request_user_input"
    ));

    // The mode-aware question facet reproduces that gate at every version.
    assert!(question_available_in_mode(
        QuestionAgent::Codex,
        Some("v0.11.1-acp"),
        AgentMode::Plan
    ));
    assert!(!question_available_in_mode(
        QuestionAgent::Codex,
        Some("v0.11.1-acp"),
        AgentMode::Default
    ));

    // A non-plan-gated agent's tool is available in its default mode, in every
    // driven mode.
    assert!(mode_offers_tool(
        QuestionAgent::Gemini,
        None,
        DEFAULT_MODE,
        "ask_user"
    ));
    for mode in [AgentMode::Default, AgentMode::Plan] {
        assert!(question_available_in_mode(
            QuestionAgent::Gemini,
            None,
            mode
        ));
    }
}

/// CM1 verification: re-expressing `classify` against the mode axis yields the
/// SAME Supported/Invalid decision it produced before, for every
/// `(agent, version, kind, mode)`. We compute the pre-CM1 reference decision
/// directly from the flat capability facets and require exact agreement.
#[test]
fn test_question_classify_preserved_over_mode_axis() {
    let versions: &[Option<&str>] = &[
        None,
        // An in-window Claude CLI release with no archive of its own: it only
        // resolves through the change-point rule, so this row would go silently
        // vacuous if that regressed.
        Some("2.1.272"),
        Some("v0.16.1-acp"),
        Some("1.2.27"),
        Some("1.14.35"),
        Some("0.2.73"),
        Some("v0.11.1-acp"),
    ];
    let kinds = [
        QuestionKind::SingleChoice,
        QuestionKind::MultiChoice,
        QuestionKind::FreeForm,
        QuestionKind::Confirmation,
    ];
    let modes = [AgentMode::Default, AgentMode::Plan];

    for &agent in QuestionAgent::ALL {
        for &version in versions {
            for &kind in &kinds {
                for &mode in &modes {
                    let got = classify_question(
                        &q(kind),
                        agent,
                        version,
                        mode,
                        QuestionTransport::Native,
                    )
                    .is_supported();
                    let want = reference_supported(agent, version, kind, mode);
                    assert_eq!(
                        got,
                        want,
                        "classify drift for {} v={version:?} kind={kind:?} mode={mode:?}: \
                         mode-aware={got} reference={want}",
                        agent.label()
                    );
                }
            }
        }
    }
}

/// The pre-CM1 reference decision computed directly from the flat capability
/// facets (mechanism present, tool surfaced over Native, plan-mode gate, kind
/// supported, single-question batch within max). This is the behavior CM1 must
/// preserve.
fn reference_supported(
    agent: QuestionAgent,
    version: Option<&str>,
    kind: QuestionKind,
    mode: AgentMode,
) -> bool {
    let Some(cap) = capability_for(agent, version) else {
        return false;
    };
    if cap.mechanism.is_none() {
        return false;
    }
    if cap.plan_mode_only && mode != AgentMode::Plan {
        return false;
    }
    if !cap.surfaced_over.contains(&QuestionTransport::Native) {
        return false;
    }
    if 1 > cap.max_questions {
        return false;
    }
    cap.supported_kinds.contains(&kind)
}

// ── ZCode goal mode ─────────────────────────────────────────────────────────
//
// Zai-ZCode.md § Agent-Question Automation & Capability-Model Obligations,
// item 6, and the issue
// `issues/2026-12-10-zcode-goal-mode-entry-is-not-in-the-mode-table-though-obligation-6-is-marked-done.org`:
// record each goal-mode entry mechanism per version, and only a measured one.

/// The ZCode version whose `zcode --help` the spec records (obligation 6:
/// "`/mode plan` and `/goal` are the in-session commands it lists"), and the
/// version of the only captured fixture, `agent-requests/zcode/0.18.0/`.
const ZCODE_MEASURED_VERSION: &str = "0.18.0";

/// A ZCode version below the measured one: nothing is measured for it.
const ZCODE_OLDER_VERSION: &str = "0.17.0";

/// The goal mode's id, spelled out rather than imported, so that this file
/// compiles against a table without the mode and the test fails on its
/// assertion instead.
const GOAL: &str = "goal";

/// The versions the ZCode tests query: none in hand, one below the measured
/// version, the measured version, and a later one its change point reaches.
const ZCODE_QUERIED_VERSIONS: [Option<&str>; 4] = [
    None,
    Some(ZCODE_OLDER_VERSION),
    Some(ZCODE_MEASURED_VERSION),
    Some("0.19.0"),
];

/// Write `body` to a log file unique to this test run, so that a failure names
/// the file instead of printing the table inline.
fn write_unique_test_log(name: &str, body: &str) -> PathBuf {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/capability_model_cm1");
    std::fs::create_dir_all(&dir).expect("create the capability-model test log directory");
    let mut log = tempfile::Builder::new()
        .prefix(&format!("{name}-"))
        .suffix(".log")
        .tempfile_in(&dir)
        .expect("create a unique capability-model test log");
    log.write_all(body.as_bytes()).expect("write the capability-model test log");
    log.flush().expect("flush the capability-model test log");
    let (_, path) = log.keep().expect("keep the capability-model test log");
    path
}

/// `log=<path> (<size> bytes)`, for an assertion message.
fn log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", path.display())
}

/// ZCode's modes as the table resolves them at each queried version, and where
/// the `goal` feature resolves.
fn zcode_mode_table_report() -> String {
    let mut report = String::from("ZCode modes per queried version\n");
    for version in ZCODE_QUERIED_VERSIONS {
        let _ = writeln!(report, "version {version:?}:");
        for descriptor in modes_for(QuestionAgent::Zcode, version) {
            let _ = writeln!(report, "  {descriptor:?}");
        }
        let goal = resolve_feature(QuestionAgent::Zcode, version, GOAL);
        let _ = writeln!(report, "  resolve_feature({GOAL:?}) = {goal:?}");
    }
    report
}

/// ZCode's goal mode is in the mode table with each MEASURED entry mechanism,
/// per version (Zai-ZCode.md obligation 6).
///
/// `zcode --help` 0.18.0 lists the in-session `/goal` command, so the `goal`
/// mode is entered with that slash command from 0.18.0 on. The `--target`
/// launch flag is known only from the handbook; with no measurement it is not
/// recorded, and no goal mode is claimed below the measured version or for a
/// caller with no version in hand.
///
/// @tag agent-question
/// @spec specs/3rd-Party-Agents/Zai-ZCode.md
#[test]
fn test_zcode_goal_mode_records_the_measured_slash_command() {
    let log = write_unique_test_log("zcode_goal_mode", &zcode_mode_table_report());
    let hint = log_hint(&log);

    let goal = mode_descriptor(QuestionAgent::Zcode, Some(ZCODE_MEASURED_VERSION), GOAL)
        .unwrap_or_else(|| {
            panic!(
                "ZCode {ZCODE_MEASURED_VERSION} has no `{GOAL}` mode descriptor, though its \
                 `--help` lists `/goal`; {hint}"
            )
        });
    assert_eq!(goal.mode_id, GOAL, "{hint}");
    // Per version: the row is anchored at the version whose `--help` was read.
    assert!(
        matches!(goal.versions, VersionScope::From(anchor) if anchor == ZCODE_MEASURED_VERSION),
        "the goal row must hold from {ZCODE_MEASURED_VERSION} on, got {:?}; {hint}",
        goal.versions
    );
    assert_eq!(
        goal.entry,
        Some(ModeEntryMechanism::SlashCommand("/goal")),
        "the measured goal-mode entry is the in-session `/goal`; {hint}"
    );
    // ZCode has no ACP transport: `/goal` is typed into the native TUI.
    assert_eq!(
        goal.facets.transports,
        [QuestionTransport::Native],
        "{hint}"
    );

    // The feature resolver (`ah session goal`, CM2) reaches the native entry.
    assert_eq!(
        resolve_feature(QuestionAgent::Zcode, Some(ZCODE_MEASURED_VERSION), GOAL),
        FeatureResolution::Available {
            mode_id: GOAL.to_string(),
            entry: Some(ModeEntryMechanism::SlashCommand("/goal")),
        },
        "{hint}"
    );
    let listed: Vec<&str> = modes_for(QuestionAgent::Zcode, Some(ZCODE_MEASURED_VERSION))
        .map(|descriptor| descriptor.mode_id)
        .collect();
    assert_eq!(listed, [DEFAULT_MODE, PLAN_MODE, GOAL], "{hint}");

    // Nothing unmeasured is claimed: no goal mode without a version in hand or
    // below the measured version ...
    for version in [None, Some(ZCODE_OLDER_VERSION)] {
        assert!(
            mode_descriptor(QuestionAgent::Zcode, version, GOAL).is_none(),
            "ZCode {version:?}: goal mode is not measured there, so the table must not \
             claim it; {hint}"
        );
    }
    // ... and no ZCode mode is entered with the unmeasured `--target` flag.
    let target_modes: Vec<&str> = MODES
        .iter()
        .filter(|descriptor| descriptor.agent == QuestionAgent::Zcode)
        .filter(|descriptor| {
            matches!(
                &descriptor.entry,
                Some(ModeEntryMechanism::LaunchFlag(flag)) if flag.starts_with("--target")
            )
        })
        .map(|descriptor| descriptor.mode_id)
        .collect();
    assert!(
        target_modes.is_empty(),
        "`--target` has no measurement (Zai-ZCode.md obligation 6), yet the modes \
         {target_modes:?} are entered with it; record it only with its measurement (a row \
         holds one entry, so beside `/goal` it needs a second) and update this test; {hint}"
    );
}

/// Control for the goal-mode record: ZCode's `build` (default) and `plan`
/// descriptors stay as M12 recorded them from `zcode --help` 0.18.0 at every
/// queried version, and a caller with no version in hand still sees exactly
/// those two modes, with the `goal` feature on the build mode's `goal` tool.
///
/// @tag agent-question
/// @spec specs/3rd-Party-Agents/Zai-ZCode.md
#[test]
fn test_zcode_build_and_plan_descriptors_unchanged() {
    let log = write_unique_test_log("zcode_build_and_plan", &zcode_mode_table_report());
    let hint = log_hint(&log);

    for version in ZCODE_QUERIED_VERSIONS {
        let build = mode_descriptor(QuestionAgent::Zcode, version, DEFAULT_MODE)
            .unwrap_or_else(|| panic!("ZCode {version:?} has no default mode; {hint}"));
        assert_eq!(build.native_name, "build", "{version:?}; {hint}");
        assert_eq!(build.entry, None, "{version:?}; {hint}");
        assert!(build.facets.question_available, "{version:?}; {hint}");
        assert_eq!(
            build.facets.tools,
            ["AskUserQuestion", "EnterPlanMode", "goal"],
            "{version:?}; {hint}"
        );
        assert_eq!(
            build.facets.approval,
            ApprovalBehavior::PromptsForApproval,
            "{version:?}; {hint}"
        );
        assert_eq!(
            build.facets.transports,
            [QuestionTransport::Native],
            "{version:?}; {hint}"
        );

        let plan = mode_descriptor(QuestionAgent::Zcode, version, PLAN_MODE)
            .unwrap_or_else(|| panic!("ZCode {version:?} has no plan mode; {hint}"));
        assert_eq!(plan.native_name, "plan", "{version:?}; {hint}");
        assert_eq!(
            plan.entry,
            Some(ModeEntryMechanism::LaunchFlag("--mode plan")),
            "{version:?}; {hint}"
        );
        assert!(plan.facets.question_available, "{version:?}; {hint}");
        assert_eq!(
            plan.facets.tools,
            ["AskUserQuestion", "ExitPlanMode"],
            "{version:?}; {hint}"
        );
        assert_eq!(
            plan.facets.approval,
            ApprovalBehavior::PlanningReadOnly,
            "{version:?}; {hint}"
        );
        assert_eq!(
            plan.facets.transports,
            [QuestionTransport::Native],
            "{version:?}; {hint}"
        );
    }

    let versionless: Vec<&str> = modes_for(QuestionAgent::Zcode, None)
        .map(|descriptor| descriptor.mode_id)
        .collect();
    assert_eq!(versionless, [DEFAULT_MODE, PLAN_MODE], "{hint}");
    assert_eq!(
        resolve_feature(QuestionAgent::Zcode, None, GOAL),
        FeatureResolution::Available {
            mode_id: DEFAULT_MODE.to_string(),
            entry: None,
        },
        "{hint}"
    );
}
