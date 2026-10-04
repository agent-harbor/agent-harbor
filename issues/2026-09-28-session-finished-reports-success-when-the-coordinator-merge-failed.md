# `session.finished` reports a review run as succeeded when the coordinator merge failed and the reviewers' work was lost

|             |                                                                                                |
| ----------- | ---------------------------------------------------------------------------------------------- |
| Status      | open                                                                                           |
| Recorded    | 2026-09-28                                                                                     |
| Observed in | agent-harbor @ 80cfc7fcde                                                                      |
| Area        | `crates/ah-notification-routing/src/agent_session_producers.rs`; `crates/ah-cli/src/review.rs` |

## Observed

A two-reviewer ZFS cow-overlay run whose coordinator merge failed outright published:

```json
{
  "id": 18,
  "kind": "session.finished",
  "severity": "info",
  "summary": "review ea83bfc1-e32e-456c-a501-8e36f55201fa succeeded: 2 reviewers, 2 passed, 0 failed after 31m56s",
  "follow_up": "ah session report ea83bfc1-e32e-456c-a501-8e36f55201fa",
  "trust": "substrate"
}
```

The same run had already printed:

```
Error: coordinator merge into ah-review/<run-id> failed:
  fatal: bad revision 'ah-review-security-injection-7a7d9073'
```

and one reviewer's committed security fix was destroyed with its workspace. The
notification an agent is meant to act on said `succeeded`.

The cause is that the run's outcome is rolled up from worker verdicts alone —
`RunTally` over `FinishedRun.workers` — and never consults whether the coordinator
merge, or the collection that precedes it, succeeded. Each reviewer honestly reported
`pass`: it found an issue, fixed it, ran its tests, committed. No reviewer is in a
position to know its commit never left its workspace.

## Expected

`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned"
defines the event as published on "the session reaching a terminal state
(succeeded/failed/cancelled)" and justifies it because otherwise "The parent is
otherwise polling, or worse acting on the assumption that work is still running". An
event that says `succeeded` for a run that lost its output is worse than the absence it
replaces: the parent stops looking.

`specs/Code-Review-Agents/Code-Review-Agents-Overview.md` § "Supervisor Policy" makes
merging part of the outcome rather than a step after it:

> - **Fixed Issues**: Automatically merged if verification tests pass.

A run in which that did not happen has not succeeded, whatever its reviewers reported.

**Where the specification is incomplete.** The notification spec does not say how a
run's terminal state is _derived_ when the unit of work has parts that can fail
independently of its workers — it names the three states without saying who computes
them from what. **Proposed**: a fan-out run's terminal state is the conjunction of its
workers' verdicts **and** of the steps the run itself owns (collection, merge,
post-completion); any of those failing makes the run `failed`, and the summary says
which part failed.

## Evidence

Monitor stdout and the run log are quoted above, from the same run
(`ea83bfc1-e32e-456c-a501-8e36f55201fa`). `finished_summary` builds its text from
`RunTally` only; `FinishedRun` carries no merge outcome to consult, which is why this
is a design gap rather than a missed `if`.

Not established: whether `ah implement`'s TypeScript path has the same gap. It calls
`collectReviewerBranches` so it is far less likely to lose work, but I did not check
how it derives its own terminal state.

## Suggested direction (optional)

Give `FinishedRun` the run-owned outcomes and fold them into `RunTally::outcome`. The
cheap alternative — leaving the rollup alone and relying on the non-zero exit code — is
not sufficient here, because the notification exists precisely for a parent that is
_not_ watching the exit code.

## Related

- `issues/2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces.md` — the loss this event mis-reported
- `specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned", § "The final report"
