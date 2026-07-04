// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M5** verification: the execution-engine default
//! for the task-submission commands (`ah task` / `ah implement` / `ah plan` /
//! `ah research`) is `agent-harbor` — so, via the engine-derived default, they
//! default to `--auto-answer all` — while the direct agent launchers
//! (`ah agent start`, `ah <agent>`) stay `native` (and therefore
//! `--auto-answer none`) unless `--task-executor` is given.
//!
//! See `specs/Public/Agent-Question-Automation.md` §"Engine-derived default"
//! and `specs/Public/Configuration.md` §"[manager] Section".
//!
//! @tag cli
//! @spec specs/Public/Agent-Question-Automation.milestones.org

use ah_cli::auto_answer::{
    AGENT_LAUNCHER_DEFAULT_ENGINE, TASK_COMMAND_DEFAULT_ENGINE, resolve_auto_answer,
};
use ah_cli::common_agent_flags::CommonAgentFlags;
use ah_cli::implement::ImplementArgs;
use ah_cli::plan::PlanArgs;
use ah_cli::research_cmd::ResearchArgs;
use ah_cli::task::TaskCreateArgs;
use ah_domain_types::{AutoAnswerCategory as Cat, TaskExecutorEngine as Eng};
use clap::Parser;

#[derive(Parser)]
struct ImplementWrapper {
    #[command(flatten)]
    args: ImplementArgs,
}

#[derive(Parser)]
struct PlanWrapper {
    #[command(flatten)]
    args: PlanArgs,
}

#[derive(Parser)]
struct ResearchWrapper {
    #[command(flatten)]
    args: ResearchArgs,
}

#[derive(Parser)]
struct CommonWrapper {
    #[command(flatten)]
    args: CommonAgentFlags,
}

#[test]
fn test_task_commands_default_engine_agent_harbor() {
    // The task-command engine default constant is agent-harbor; the launcher
    // default constant is native.
    assert_eq!(TASK_COMMAND_DEFAULT_ENGINE, Eng::AgentHarbor);
    assert_eq!(AGENT_LAUNCHER_DEFAULT_ENGINE, Eng::Native);

    // ---- ah task: no --task-executor surface → always the agent-harbor ----
    // engine → default --auto-answer all.
    let task = TaskCreateArgs::default();
    assert_eq!(task.effective_engine(), Eng::AgentHarbor);
    assert_eq!(task.resolved_auto_answer(), vec![Cat::All]);

    // ---- ah implement / ah plan / ah research: orchestrated loop-driver ----
    // commands default to agent-harbor → default --auto-answer all.
    let implement = ImplementWrapper::parse_from(["implement", "M1"]).args;
    assert_eq!(implement.effective_engine(), Eng::AgentHarbor);
    assert_eq!(implement.resolved_auto_answer(), vec![Cat::All]);

    let plan = PlanWrapper::parse_from(["plan", "build a thing"]).args;
    assert_eq!(plan.effective_engine(), Eng::AgentHarbor);
    assert_eq!(plan.resolved_auto_answer(), vec![Cat::All]);

    let research = ResearchWrapper::parse_from(["research", "a topic"]).args;
    assert_eq!(research.effective_engine(), Eng::AgentHarbor);
    assert_eq!(research.resolved_auto_answer(), vec![Cat::All]);

    // ---- An explicit --auto-answer on a task command still wins over the ----
    // engine default.
    // `ah plan`'s positional description uses `trailing_var_arg`, so flags must
    // precede the description on the command line.
    let plan_explicit =
        PlanWrapper::parse_from(["plan", "--auto-answer", "questions,feedback", "build"]).args;
    assert_eq!(
        plan_explicit.resolved_auto_answer(),
        vec![Cat::Questions, Cat::Feedback]
    );

    // ---- ah agent start / ah <agent> (CommonAgentFlags): default engine ----
    // native → default --auto-answer none.
    let common = CommonWrapper::parse_from(["start"]).args;
    assert_eq!(common.task_executor, Eng::Native);
    assert_eq!(
        resolve_auto_answer(common.auto_answer.clone(), common.task_executor),
        vec![Cat::None],
        "native launcher defaults to none"
    );

    // Passing --task-executor agent-harbor to a launcher flips it to all.
    let common_ah = CommonWrapper::parse_from(["start", "--task-executor", "agent-harbor"]).args;
    assert_eq!(common_ah.task_executor, Eng::AgentHarbor);
    assert_eq!(
        resolve_auto_answer(common_ah.auto_answer.clone(), common_ah.task_executor),
        vec![Cat::All]
    );

    // An explicit --auto-answer on a launcher wins regardless of engine.
    let common_explicit = CommonWrapper::parse_from(["start", "--auto-answer", "permissions"]).args;
    assert_eq!(
        resolve_auto_answer(
            common_explicit.auto_answer.clone(),
            common_explicit.task_executor
        ),
        vec![Cat::Permissions]
    );
}
