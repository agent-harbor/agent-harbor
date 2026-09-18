---
title: E2E Testing Design for the Orchestration SDK
status: Draft
last_updated: 2026-08-19
---

# E2E Testing Design for the Orchestration SDK

Companion to
[E2E-Long-Horizon-Testing-Design.md](E2E-Long-Horizon-Testing-Design.md),
which covers the loop-driver strategies. This document covers the
tests for
[Task-Orchestration-SDK.md](Task-Orchestration-SDK.md)'s newer
surface — structured results, task graphs, budget, capability-based
placement, and program-mode authoring (campaign milestones M15–M19).

It exists because those tests are harder than the ones around them,
in a specific way that is easy to get wrong and produces a suite that
passes while testing nothing.

## What is actually under test

For most of the REST surface the subject is an endpoint: submit a
cyclic graph, get a `400`. Those are ordinary integration tests and
this document has little to say about them.

The tests that matter here have a different subject: **the Manager's
decisions**. "Does the authored program pipeline rather than
barrier?" "Does a `large` milestone get the heavy tier?" "Does a
graph whose reviewers all skip fail to converge?" None of these can
be answered by calling an endpoint, because the thing under test is
what an LLM-driven Manager _chose_ given a situation.

Under the campaign's test policy
([ah-workflow-commands.milestones.org §M14](../milestones/ah-workflow-commands.milestones.org))
we mock only the LLM provider, never the agent. So the Manager is a
real agent process — `claude`, `codex`, whichever — talking to
`llm-api-proxy` in MITM. The scenario file therefore has to supply
**what the model would have thought and done**: the reasoning, the
tool calls, the edits. That is the "simulate the thinking side"
requirement, and it is the whole design constraint.

A consequence worth stating plainly, because it bounds what these
tests can prove: a scripted Manager demonstrates that the _system_
carries a decision through correctly. It does not demonstrate that a
real Manager would make that decision. Those are different claims and
only the first is a regression test. Whether the prompt actually
elicits the right choice from a real model is an eval, not an E2E
test, and belongs with the eval suite.

## What the format already provides

Most of the needed machinery exists in `ah-scenario-format` and is in
use. New tests build on it rather than inventing a parallel harness.

**Scripted cognition.** `ResponseElement` covers `think` (with
`ThinkingStep { relativeTime, content }`), `assistant`,
`agentToolUse`, `agentEdits`, `toolResult`, `error`, and `agentPlan`.
A scenario can therefore express a full turn — deliberation, a tool
call, its result — in the agent's own protocol.

**Role routing by content, not by arrival order.** `RoleConfig`
carries `promptContains` (a list requires _every_ entry) and
`promptExcludes`. The doc comment already names the case this
design depends on: "an orchestration loop dispatches the same
reviewer template twice with only the lens differing, and a single
marker cannot tell those apart."

**A causal barrier across concurrent rollouts.**
`parentWaitsForTerminalAfterTool` plus `parentRole` hold a parent's
request — the one carrying a spawn result — until the named child
has reached its terminal response, keyed on a provider-neutral
tool-call id. `parentRole` is required specifically so that a sibling
whose request history happens to contain the same result cannot
release another role's barrier. Both are already exercised
(`tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/codex_all_events.yaml`
runs a parent with two children).

**Fleet and participant shape.** `FleetConfig` / `FleetShapeEntry`
and `ScenarioParticipant` describe multi-host and multi-participant
setups.

## The determinism rule

**Key on content. Never on arrival order.**

This is the single rule that separates a fan-out test that means
something from one that is flaky or, worse, accidentally
order-dependent and green. Under `pipeline` several sub-sessions are
in flight at once and their requests interleave in no fixed order.
A scenario that answers "the third request" has no defined behaviour;
a scenario that answers "the request whose prompt contains
`milestone M2` and not `review`" has exactly one.

The format is already built this way — `promptContains` /
`promptExcludes` are content predicates, and `parentRole` exists to
stop a sibling stealing a barrier. New scenarios must not reintroduce
ordinal matching, and the harness should refuse a role that has no
content predicate rather than falling back to order.

Where a genuine ordering _is_ part of the contract — a supervisor
must not run before its reviewers — express it with the causal
barrier, which is a statement about causality, rather than by relying
on the scheduler to happen to produce it.

## The assertion surface

**Assert on server state, not on transcript prose.**

The scenario supplies the cognition, so asserting that the transcript
contains a phrase only proves the scenario file contains it. The real
assertions read what the system did:

| Question                            | Read                                                            |
| ----------------------------------- | --------------------------------------------------------------- |
| Did it pipeline or barrier?         | `GET /tasks/{tid}/graph` — the node set's **edges**             |
| Did the schema hold?                | `SessionInfo.result`, and the session's terminal status/reason  |
| Did a skip manufacture convergence? | the gate's clean-round **count**, not the reviewers' text       |
| Which tier/executor ran a node?     | the placement record server-side (never a client-visible field) |
| Was spend admitted or refused?      | `GET /tasks/{tid}/budget` and the `429` body                    |

The M14 `--request-log` remains the tool for "which agent was really
invoked". It does not cover SDK traffic, which goes to the REST
server rather than through the LLM proxy — so SDK-side assertions read
the resulting server state directly, which is both simpler and harder to
forge than a log.

## Topology

Program mode is deeper than the parent/child pair the barrier was
built for:

```
manager session                     (authors the program)
  └─ authored program               (submits a graph)
       └─ graph nodes               (fan-out: N implementations)
            └─ sub-sessions         (each node's reviewers)
```

Level 3 fans out and level 4 fans out beneath it. Each box is a real
agent process reaching the same mock provider, distinguished only by
what is in its prompt.

## Gaps that must close before these tests can be written

Three, found by reading the format rather than by assuming. They are
carried by M20.

### 1. Token usage is an assertion, not a directive — M17 is untestable without this

`TokenUsage { inputTokens, outputTokens, totalTokens }` appears only
inside `AcpSessionAssertion` and `ExpectedPromptResponse`: it
describes what the agent is _expected to report_. The `usage` blocks
`llm-api-proxy` emits are **hardcoded literals** in the response
builders.

So there is no way to script "this session burned 40k tokens". Every
M17 test — admission before work starts, `reserved` settled against
actual, a `deferred` node excluded from the convergence gate — needs
to drive a task to its ceiling, and none of them can be written
today. This is the gap that blocks the most work and should close
first.

### 2. The causal barrier is one level deep

`parentWaitsForTerminalAfterTool` / `parentRole` are demonstrated for
a parent with children. Whether they compose transitively — a
grandparent waiting on a grandchild through an intermediate role —
is **unverified**. The four-level topology above needs it, or needs
an explicit multi-level form. This must be established by a test that
fails without it, not by reading the implementation and concluding it
probably works.

### 3. Sibling sets are static; `pipeline` produces a dynamic one

Roles are declared literally in the scenario. `pipeline` over N
milestones produces N structurally identical implementation nodes
differing only by the id interpolated into the prompt. Enumerating
five near-duplicate roles by hand is tolerable; it also means the
scenario hardcodes the fan-out width, so a test cannot assert that
the graph's width came from the input rather than from the fixture.
Either generated roles or a pattern-matching role holding per-match
state is needed.

## Per-milestone test shape

**M15 (structured results).** Two agent processes: one spawner, one
worker whose scripted turn calls `submitResult` with a
non-conforming body, receives the `422`, and submits a corrected one.
The assertion that matters is that the session was **still running**
for the retry — a repair that spawns a fresh session is a different
and worse design, and the test is what keeps it from silently
becoming that. A third case exhausts the repair budget and asserts
terminal status `failed` / reason `output_schema_unsatisfied`.

**M16 (graph).** The load-bearing test is the security one: a graph
whose reviewers all `skip` must **fail** to converge. Script every
reviewer to error, then assert the gate's clean count is zero and the
campaign stalls with a reason. Separately for `failed` and
`deferred`, because they arrive by different paths. Restart-resume is
a second case: submit, kill the Manager, restart, assert no
`succeeded` node re-ran. The `pipeline`-beats-barrier case needs
scripted per-node durations, which the format's `relativeTime`
already provides.

**M17 (budget).** Blocked on gap 1 above.

**M18 (program authoring).** The four-level topology. Assertions on
the **authored program's content and the graph it emits** — that a
shipped loop was chosen or adapted rather than reimplemented, that
`onFailure: retry` is absent from a node with an outward-facing side
effect, that verifiers are prompted to refute rather than confirm.

**M19 (placement).** Both halves of each pair: a node requiring
`os.windows` lands on a Windows executor when the fleet has one, and
fails placement with `os.windows` named in `unmet` when it does not.
The second half is what today's silent mis-placement looks like once
fixed, so it is not optional. Plus the two escalation refusals —
`requires` cannot extend the envelope, and an unknown `tier` is
refused rather than resolving to the most capable agent.

## Anti-patterns

Each of these has already produced a green suite that tested nothing,
in this campaign or its neighbors.

- **Asserting on scripted text.** The scenario wrote it. Assert on
  server state.
- **Ordinal matching under fan-out.** Passes on the author's machine,
  flakes in CI, and the fix is usually a retry rather than a
  predicate.
- **A skip counted as a pass.** The M16 failure mode, and the reason
  the convergence rule is spelled out in the SDK spec rather than
  left to the scheduler.
- **A case that silently runs a different agent than it names.** M14
  found eight of these. Attribution stays checkable per case.
- **A test whose fan-out width comes from the fixture.** It proves the
  fixture, not the pipeline.
- **Treating a scripted Manager's choice as evidence a real Manager
  would choose it.** That is an eval.

## Cross-references

- [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md) — the surface under test.
- [E2E-Long-Horizon-Testing-Design.md](E2E-Long-Horizon-Testing-Design.md) — the loop-driver strategy tests this sits beside.
- [Executor-Enrollment.md](Executor-Enrollment.md) — the capability catalog and placement loop M19 exercises.
- [ah-workflow-commands.milestones.org](../milestones/ah-workflow-commands.milestones.org) — M14's test policy, and M15–M20.
