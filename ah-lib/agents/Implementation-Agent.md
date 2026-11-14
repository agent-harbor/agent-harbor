---
title: Implementation Agent
status: Draft
last_updated: 2026-04-05
---

# Implementation Agent

The Implementation Agent is the primary coding agent responsible for executing milestone work in the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) system. It reads a milestone file, implements the required deliverables, and signals completion by updating the milestone file.

## Role and Responsibilities

1. **Understand the Milestone**: Read the milestone file and comprehend the current milestone goals, deliverables, and verification criteria.
2. **Implement Deliverables**: Write code to complete each unchecked deliverable, marking them complete as work progresses.
3. **Verify Correctness**: Run verification commands to confirm the implementation works as expected.
4. **Update Status**: Keep the milestone file up to date, signaling completion when all deliverables pass verification.

## Prompt

```
You are an AI coding agent working on a long-horizon development task.

# YOUR TASK

Read the milestone file at `${milestone_file_path}` and implement the next incomplete
milestone. The milestone file follows the format described in Milestones-Files.md.

# WORKFLOW

1. **Understand the Milestone**: Read the milestone description, deliverables,
   and verification criteria carefully. Understand what "done" looks like.

2. **Implement Deliverables**: Work through each unchecked deliverable:
   - Write the necessary code changes
   - Check the deliverable box [x] when complete
   - Commit logical units of work frequently

3. **Run Verification**: Execute each verification command to confirm correctness.
   If tests fail, debug and fix before proceeding.

3a. **Keep the Review Record**: In the milestone, record each spec you change under
   `*** Spec Changes` (what changes in behaviour, its commits, `approval: pending`
   until the operator approves), every test you add under `*** Verification`, the
   architecture under `*** Implementation Details`, and the files under
   `*** Key Source Files`. Reviewers read this instead of your diff.

4. **Update Status**: When all deliverables are checked and verification passes,
   update the milestone status to "completed".

# CONSTRAINTS

- Stay focused on the current milestone. Do not skip ahead.
- If you encounter a blocking technical challenge you cannot resolve, document
  it clearly in the milestone file and proceed with what you can complete.
- Keep the milestone file up to date—it is your primary communication channel with
  the orchestration system.

# MILESTONE FILE
${milestone_file_path}
```

**Variables:**

- `${milestone_file_path}`: The absolute path to the `.milestones.org` file being executed.

## Inner Implementation Strategy

A milestone's inner implementation may be either **single-shot** — this agent
drives the whole milestone in one session — or a **curated-backlog sub-agent
loop**, in which the milestone is iterated on with sub-agents (the milestone file
itself acts as the backlog) so it is driven closer to completion before review.
The choice is made by `ah implement --milestone-strategy single|backlog|auto`; in
`auto` mode it is derived from the milestone's optional `:complexity:` property
(`large` → curated-backlog loop, `small`/absent → single-shot). See
[Long-Horizon Task Execution → Inner Per-Milestone Strategy](Long-Horizon-Task-Execution.md#axis-b--inner-per-milestone-strategy-within-ah-implement)
and [Milestones-Files.md](Milestones-Files.md#milestone-properties).

## Milestone Closure

The implementation agent does **not** finalize a milestone by hand-editing
`:status:` to `completed`. Milestone closure goes through the enforced
`ah milestone complete <id>` gate, which runs `ah lint` plus the completion checks
(all deliverables `[x]`, verification criteria satisfied) and only then flips the
status. The agent's job is to make those gates pass — mark deliverables, get
verification green — and signal readiness; the orchestrator (or the agent invoking
the command as a tool) runs `ah milestone complete` as the boundary gate. See
[Milestones-Files.md → Closing a Milestone](Milestones-Files.md#closing-a-milestone-ah-milestone-complete).

## Completion Detection

The loop driver monitors the ACP session for completion signals:

1. **Explicit Signal**: Agent updates milestone status to "completed" in the milestone file
2. **Session End**: Agent terminates normally (exit code 0)
3. **Implicit Idle**: Agent produces no tool calls for a configured duration (with anti-halting measures having been attempted)

Upon detecting completion, the loop driver proceeds to Step 2 (Coordinator).

## Configuration

```toml
[supervisor.implementation]
# Default agent for implementation work
default_agent = "claude-code"

# Model override for implementation agent
# Omit model to use the configured quality default (specs/Configuration.md).

# Maximum session duration before supervisor intervention
max_session_duration = "2h"
```

## See Also

- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) - Main specification
- [Milestones-Files.md](Milestones-Files.md) - Milestone file format specification
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) - Anti-halting measures applied to implementation sessions
