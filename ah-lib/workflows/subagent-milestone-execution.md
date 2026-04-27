# Sub-Agent Milestone Execution

This prompt instructs a supervising agent to execute milestones using
sub-agents with an implement-review-fix cycle. It is a lightweight
alternative to the full [Long-Horizon Task Execution](../../specs/Public/Long-Horizon-Task-Execution.md)
loop driver, suitable for local agents that support sub-agent spawning.

## Prompt

Use sub-agents to systematically implement the milestones, one by one.

When a sub-agent claims to have completed a particular milestone, launch
another sub-agent to verify that the required automated tests are properly
implemented and passing and that there are no other regressions in the full
test suite.

Instruct the review agent to not accept weaker tests, ignored tests, etc.
If there are regressions, iterate by tasking sub-agents with follow-up fixes.
Once all issues are fixed, review the work yourself and make sure the code
is implemented according to the original plan and meets all original goals.
If there is anything that's an unacceptable deviation from the plan, launch
more sub-agents to do the necessary corrections. The implementation agent is
responsible for updating the status file once the milestone is completed and
the review agent must verify that everything in the update is correct.

The review sub-agents can be instructed to make git commits when a particular
issue is confirmed to be fixed and there are no regressions. The initial
implementation agents should be instructed to not make git commits.

Never launch multiple sub-agents in parallel. Only one sub-agent should make
edits to the working copy at the time. The goal is to produce a commit for
each fix before starting work on the next one.

## When to Use

- With local agents (Claude Code, OpenCode, Codex) that have native sub-agent support
- When the full harness/loop driver is not needed
- For tasks with well-defined milestones in [`.milestones.org`](../specs/Milestones-Files.md) files

## Relationship to Full Harness

This pattern covers the implement-review-fix inner loop. It does not include:

- Anti-halting detection (handled by the agent platform)
- Research integration (the supervising agent can invoke `ah ask --deep-research` manually)
- Human feedback integration (the supervising agent can ask directly)

For tasks requiring those capabilities, use the full
[Long-Horizon Task Execution](../../specs/Public/Long-Horizon-Task-Execution.md) loop driver.
