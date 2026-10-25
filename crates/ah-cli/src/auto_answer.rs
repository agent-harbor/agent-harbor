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
}
