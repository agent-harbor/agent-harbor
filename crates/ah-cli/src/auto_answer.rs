// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of the single `--auto-answer` knob.
//!
//! `--auto-answer` takes a **set** of [`AutoAnswerCategory`] values and is the
//! user-facing surface over the Manager's internal `ConsentBoundary`
//! (`crates/ah-manager-agent/src/decision/boundary.rs`). It participates in the
//! standard precedence chain — CLI flag > `AH_AUTO_ANSWER` env > repo-user >
//! repo > user > system — and, like every precedence-participating option, is
//! declared as `Option<Vec<AutoAnswerCategory>>` with **no clap
//! `default_value`** (`specs/Configuration.md`): the default is applied
//! **after** the layers merge and **after** the execution engine is resolved.
//!
//! [`resolve_auto_answer`] is that post-merge resolution step. It takes the
//! explicit set (already merged across CLI/env/config by the precedence engine,
//! `None` if no layer set it) and the resolved [`TaskExecutorEngine`], and
//! returns the effective category set:
//!
//! - explicit set present → use it verbatim (even the empty set / `none`);
//! - otherwise engine-derived default: engine ∈ {`agent-harbor`,
//!   `manager-harness`} → `[all]`; engine = `native` → `[none]`.
//!
//! The resulting set is then compiled into a `ConsentBoundary` via
//! [`ah_manager_agent::decision::consent_boundary_from_categories`] and fed into
//! `DecisionFramework::decide`.

use ah_domain_types::{AutoAnswerCategory, TaskExecutorEngine};

/// Apply the engine-derived default to an (already precedence-merged) explicit
/// `--auto-answer` set.
///
/// `explicit` is the value produced by the precedence chain (CLI > env >
/// config): `Some(set)` when any layer set `--auto-answer` / `AH_AUTO_ANSWER` /
/// `[manager] auto-answer`, `None` when no layer did. When `None`, the default
/// is derived from the resolved execution engine (never a clap default):
///
/// - engine ∈ {`agent-harbor`, `manager-harness`} → `[all]`
/// - engine = `native` → `[none]`
///
/// An explicit empty set is honored (it resolves to the empty set — i.e.
/// `none`), because "the user passed `--auto-answer none`" must not fall through
/// to the engine default.
pub fn resolve_auto_answer(
    explicit: Option<Vec<AutoAnswerCategory>>,
    engine: TaskExecutorEngine,
) -> Vec<AutoAnswerCategory> {
    match explicit {
        Some(set) => set,
        None => match engine {
            TaskExecutorEngine::AgentHarbor | TaskExecutorEngine::ManagerHarness => {
                vec![AutoAnswerCategory::All]
            }
            TaskExecutorEngine::Native => vec![AutoAnswerCategory::None],
        },
    }
}

/// The execution-engine default for a *task-submission* command
/// (`ah task` / `ah implement` / `ah plan` / `ah research`).
///
/// These commands default their execution engine to `agent-harbor` (so, via the
/// engine-derived default above, they default to `--auto-answer all`) unless the
/// user explicitly selects an engine. `ah agent start` and the direct
/// `ah <agent>` launchers keep `native` (and therefore `none`).
pub const TASK_COMMAND_DEFAULT_ENGINE: TaskExecutorEngine = TaskExecutorEngine::AgentHarbor;

/// The execution-engine default for the direct agent launchers
/// (`ah agent start`, `ah <agent>`): `native`, and therefore `--auto-answer
/// none`, unless `--task-executor` is given.
pub const AGENT_LAUNCHER_DEFAULT_ENGINE: TaskExecutorEngine = TaskExecutorEngine::Native;

// ── The Manager block of a launched session ─────────────────────────────────────

/// The Manager block a direct launch (`ah <agent>`, `ah agent start`) records
/// on its session: the same block a task carries (`autoAnswer`,
/// `autoAnswerTiming`), stored and enforced the same way
/// (`specs/Manager-Agent.md` FM-AREQ8; operator decision 2026-11-24).
///
/// `auto_answer` is the resolved `--auto-answer` set ([`resolve_auto_answer`])
/// and `timing` the resolved `--auto-answer-timing`. A set that grants nothing
/// (empty, or only `none`) is **no consent**, and the session gets no block at
/// all, as it did before the launchers carried one: the Manager then drafts
/// only. The timing is sent only when it differs from the default `elapsed`,
/// which is what an absent value reads as.
#[must_use]
pub fn launch_manager_request(
    auto_answer: Vec<AutoAnswerCategory>,
    timing: ah_domain_types::AutoAnswerTiming,
) -> Option<ah_rest_api_contract::ManagerRequest> {
    if auto_answer.iter().all(|category| *category == AutoAnswerCategory::None) {
        return None;
    }
    Some(ah_rest_api_contract::ManagerRequest {
        auto_answer,
        question_automation: None,
        auto_answer_timing: (timing != ah_domain_types::AutoAnswerTiming::default())
            .then_some(timing),
    })
}

/// [`launch_manager_request`] for a launch whose flags are `auto_answer` and
/// `timing`, resolved against `config` (`AH_AUTO_ANSWER`,
/// `AH_AUTO_ANSWER_TIMING` and the `[manager]` file layers) and the launch's
/// execution `engine`, whose default set is `none` for `native`.
pub fn resolve_launch_manager_request(
    auto_answer: Option<Vec<AutoAnswerCategory>>,
    timing: Option<ah_domain_types::AutoAnswerTiming>,
    engine: TaskExecutorEngine,
    config: &crate::config::ConfigResult,
) -> anyhow::Result<Option<ah_rest_api_contract::ManagerRequest>> {
    let set = resolve_auto_answer(auto_answer.or_else(|| config.config.auto_answer()), engine);
    let timing = crate::auto_answer_timing::resolve_auto_answer_timing_from_config(timing, config)?;
    Ok(launch_manager_request(set, timing))
}

// ── Question routing under `question_automation.mode` ───────────────────────────
//
// `--auto-answer` decides WHETHER a category may be answered without a human;
// `question_automation.mode` decides WHO answers. `ah workspace init --template
// zero-human-company` writes `question_automation.mode = "oracle-consensus"`
// (specs/Workspace-Templates.md, "Materialization Details"); this is its
// consumer. The pure functions below are shared by every task-submission
// command, and the server applies the same `QuestionAutomationMode::apply_to`
// to `CreateTaskRequest.manager` so a REST client cannot route a question to the
// human Inbox in a zero-human workspace.

use ah_domain_types::{ORACLE_CONSENSUS_ORACLES, QuestionAutomationMode};

/// Where a blocking clarifying question goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionRoute {
    /// The human Inbox: nothing may answer it automatically.
    HumanInbox,
    /// The Manager Agent answers (`--auto-answer` allows `questions`).
    Manager,
    /// The persistent oracles answer from existing textual artifacts, and at
    /// least `min_vendors` independent model families must agree. The question
    /// never waits in the human Inbox.
    OracleConsensus {
        /// The oracles forked to answer (`@spec-index`, `@coordinator`).
        oracles: [&'static str; 2],
        /// Independent model families required for consensus.
        min_vendors: u32,
    },
}

/// Decide where a blocking clarifying question goes.
///
/// `auto_answer` is the resolved `--auto-answer` set (see
/// [`resolve_auto_answer`]); `min_vendors` is the workspace's
/// `min_review_vendors` (`OrgContext::circuit_breaker_policy`'s
/// `min_consensus_vendors`).
///
/// Under [`QuestionAutomationMode::OracleConsensus`] the answer is always the
/// oracles: the mode forces `questions` into the answerable set
/// ([`QuestionAutomationMode::apply_to`]), so even an explicit `--auto-answer
/// none` cannot send a question to a human in a zero-human workspace.
pub fn route_blocking_question(
    auto_answer: &[AutoAnswerCategory],
    mode: QuestionAutomationMode,
    min_vendors: u32,
) -> QuestionRoute {
    match mode {
        QuestionAutomationMode::OracleConsensus => QuestionRoute::OracleConsensus {
            oracles: ORACLE_CONSENSUS_ORACLES,
            min_vendors: min_vendors.max(1),
        },
        QuestionAutomationMode::Manager => {
            if auto_answer
                .iter()
                .any(|c| matches!(c, AutoAnswerCategory::Questions | AutoAnswerCategory::All))
            {
                QuestionRoute::Manager
            } else {
                QuestionRoute::HumanInbox
            }
        }
    }
}

/// A warning for the operator when `question_automation.mode` overrides an
/// explicit `--auto-answer` choice that would have left clarifying questions
/// for a human (for example `--auto-answer none`). `None` when nothing is
/// overridden: no explicit choice was made, the mode is `manager`, or the
/// explicit set already covers `questions`.
pub fn question_mode_override_notice(
    explicit: Option<&[AutoAnswerCategory]>,
    mode: QuestionAutomationMode,
) -> Option<String> {
    let explicit = explicit?;
    if explicit.is_empty() || mode.apply_to(explicit.to_vec()) == explicit {
        return None;
    }
    let named: Vec<String> = explicit.iter().map(|c| c.to_string()).collect();
    Some(format!(
        "question_automation.mode = \"{mode}\" overrides --auto-answer {}: clarifying \
         questions are answered by oracle consensus and never wait in the human Inbox",
        named.join(",")
    ))
}

/// Read `question_automation.mode` from the merged configuration (JSON).
///
/// Absent means the default [`QuestionAutomationMode::Manager`]. Accepts the
/// snake_case key the template materializer writes and its kebab-case spelling.
/// An unrecognised mode is an error, never a silent fallback to the human
/// Inbox path.
pub fn question_automation_mode_from_config(
    resolved_config: &serde_json::Value,
) -> Result<QuestionAutomationMode, String> {
    let section = resolved_config
        .get("question_automation")
        .or_else(|| resolved_config.get("question-automation"));
    let Some(mode) = section.and_then(|s| s.get("mode")) else {
        return Ok(QuestionAutomationMode::default());
    };
    mode.as_str()
        .ok_or_else(|| "question_automation.mode must be a string".to_string())?
        .parse()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_manager_agent::decision::{ConsentBoundary, consent_boundary_from_categories};

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_set_wins_over_engine_default() {
        // An explicit CLI/env/config set is used verbatim regardless of engine.
        let explicit = Some(vec![AutoAnswerCategory::Questions]);
        assert_eq!(
            resolve_auto_answer(explicit.clone(), TaskExecutorEngine::Native),
            vec![AutoAnswerCategory::Questions]
        );
        assert_eq!(
            resolve_auto_answer(explicit, TaskExecutorEngine::AgentHarbor),
            vec![AutoAnswerCategory::Questions]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_none_is_honored_not_overridden() {
        // `--auto-answer none` (an explicit empty-set shorthand) must not fall
        // through to the engine default even under agent-harbor.
        let explicit = Some(vec![AutoAnswerCategory::None]);
        assert_eq!(
            resolve_auto_answer(explicit, TaskExecutorEngine::AgentHarbor),
            vec![AutoAnswerCategory::None]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn engine_default_all_for_orchestrated_none_for_native() {
        assert_eq!(
            resolve_auto_answer(None, TaskExecutorEngine::AgentHarbor),
            vec![AutoAnswerCategory::All]
        );
        assert_eq!(
            resolve_auto_answer(None, TaskExecutorEngine::ManagerHarness),
            vec![AutoAnswerCategory::All]
        );
        assert_eq!(
            resolve_auto_answer(None, TaskExecutorEngine::Native),
            vec![AutoAnswerCategory::None]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resolved_default_compiles_to_expected_boundary() {
        // agent-harbor default → all → every gated flag on.
        let ah = resolve_auto_answer(None, TaskExecutorEngine::AgentHarbor);
        assert_eq!(
            consent_boundary_from_categories(&ah),
            ConsentBoundary::permissive()
        );
        // native default → none → only allow_continue.
        let native = resolve_auto_answer(None, TaskExecutorEngine::Native);
        let b = consent_boundary_from_categories(&native);
        assert!(b.allow_continue);
        assert!(!b.allow_async_feedback);
        assert!(!b.allow_answer_blocking);
        assert!(!b.allow_product_decision);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn oracle_consensus_never_routes_to_the_human_inbox() {
        use AutoAnswerCategory as C;
        for set in [
            vec![],
            vec![C::None],
            vec![C::Feedback],
            vec![C::Questions],
            vec![C::All],
        ] {
            assert_eq!(
                route_blocking_question(&set, QuestionAutomationMode::OracleConsensus, 3),
                QuestionRoute::OracleConsensus {
                    oracles: ["@spec-index", "@coordinator"],
                    min_vendors: 3
                },
                "{set:?}"
            );
        }
        // A zero vendor count cannot make a consensus of nobody.
        assert!(matches!(
            route_blocking_question(&[], QuestionAutomationMode::OracleConsensus, 0),
            QuestionRoute::OracleConsensus { min_vendors: 1, .. }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn overriding_an_explicit_auto_answer_choice_is_announced() {
        use AutoAnswerCategory as C;
        let oc = QuestionAutomationMode::OracleConsensus;
        let notice = question_mode_override_notice(Some(&[C::None]), oc).expect("notice");
        assert!(notice.contains("--auto-answer none"), "{notice}");
        assert!(question_mode_override_notice(Some(&[C::Feedback]), oc).is_some());
        // Nothing overridden: no explicit choice, covered set, or manager mode.
        assert_eq!(question_mode_override_notice(None, oc), None);
        assert_eq!(question_mode_override_notice(Some(&[]), oc), None);
        assert_eq!(question_mode_override_notice(Some(&[C::All]), oc), None);
        assert_eq!(
            question_mode_override_notice(Some(&[C::Questions]), oc),
            None
        );
        assert_eq!(
            question_mode_override_notice(Some(&[C::None]), QuestionAutomationMode::Manager),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn manager_mode_follows_the_auto_answer_set() {
        use AutoAnswerCategory as C;
        let route = |set: &[C]| route_blocking_question(set, QuestionAutomationMode::Manager, 1);
        assert_eq!(route(&[C::Questions]), QuestionRoute::Manager);
        assert_eq!(route(&[C::All]), QuestionRoute::Manager);
        assert_eq!(route(&[C::None]), QuestionRoute::HumanInbox);
        assert_eq!(
            route(&[C::Permissions, C::Feedback]),
            QuestionRoute::HumanInbox
        );
        assert_eq!(route(&[]), QuestionRoute::HumanInbox);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn question_automation_mode_reads_both_key_spellings_and_rejects_unknowns() {
        use serde_json::json;
        let read = question_automation_mode_from_config;
        assert_eq!(read(&json!({})), Ok(QuestionAutomationMode::Manager));
        assert_eq!(
            read(&json!({ "question_automation": { "mode": "oracle-consensus" } })),
            Ok(QuestionAutomationMode::OracleConsensus)
        );
        assert_eq!(
            read(&json!({ "question-automation": { "mode": "oracle_consensus" } })),
            Ok(QuestionAutomationMode::OracleConsensus)
        );
        assert!(read(&json!({ "question_automation": { "mode": "telepathy" } })).is_err());
        assert!(read(&json!({ "question_automation": { "mode": 3 } })).is_err());
    }

    /// A direct launch's Manager block (BRM6, FM-AREQ8): a set that grants
    /// something becomes the task's block, with the timing only when it is
    /// not the default; a set that grants nothing records no block at all.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_records_a_manager_block_only_when_it_consents() {
        use AutoAnswerCategory as C;
        use ah_domain_types::AutoAnswerTiming as T;
        let block = launch_manager_request(vec![C::Questions], T::Earliest)
            .expect("a launch that grants questions consents");
        assert_eq!(block.auto_answer, vec![C::Questions]);
        assert_eq!(block.auto_answer_timing, Some(T::Earliest));
        assert_eq!(block.question_automation, None);
        assert_eq!(
            serde_json::to_value(&block).unwrap(),
            serde_json::json!({ "autoAnswer": ["questions"], "autoAnswerTiming": "earliest" }),
            "the same JSON as a task's and POST /api/v1/sessions' block"
        );
        let block = launch_manager_request(vec![C::All], T::Elapsed).expect("all consents");
        assert_eq!(
            block.auto_answer_timing, None,
            "the default timing is left out, as a task sends it"
        );
        // The direct launchers' default (`native` → `none`), an explicit
        // `none`, and an empty set grant nothing.
        let default = resolve_auto_answer(None, AGENT_LAUNCHER_DEFAULT_ENGINE);
        assert_eq!(launch_manager_request(default, T::Earliest), None);
        assert_eq!(launch_manager_request(vec![C::None], T::Elapsed), None);
        assert_eq!(launch_manager_request(vec![], T::Elapsed), None);
        // `--task-executor agent-harbor` defaults to `all`, as for a task.
        let orchestrated = resolve_auto_answer(None, TaskExecutorEngine::AgentHarbor);
        assert_eq!(
            launch_manager_request(orchestrated, T::Elapsed).map(|block| block.auto_answer),
            Some(vec![C::All])
        );
    }
}
