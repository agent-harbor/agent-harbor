# Iterative Planning — Decision Record

This document records the design decisions taken at scope-freeze time for
the iterative-planning feature (`ah plan`). Each decision answers a single
open question raised in the Introduction of
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
and binds every downstream milestone (IP-M1 through IP-M14) to a single
recommendation. The companion documents are the user-facing spec
[`Iterative-Planning.md`](Iterative-Planning.md), the design rationale at
[`ah-lib/guides/Iterative-Planning-Pattern.md`](../../ah-lib/guides/Iterative-Planning-Pattern.md),
and the risk register at
[`Iterative-Planning-Risks.md`](Iterative-Planning-Risks.md).

Decisions are listed in the order the Introduction lists them. Each entry
follows the same three-part shape: **Question** (the question being
closed), **Decision** (the verdict, in one sentence), and **Rationale**
(one paragraph explaining why).

## D1. Execution-mode placement

_(SUPERSEDED 2026-06-05 — see Architecture revision in
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org).)_

The original decision extended `taskExecutor` with a `mode =
"iterative-planning"` discriminator and a matching
`iterativePlanning` property bundle. The architecture revision
removed both: the iterative-planning feature is now a _prompt
generator_ driving a single agent invocation. The standard
task-launch path applies; no special `mode` is required.

The substituted outer-agent prompt carries the entire planning
workflow (Phase A–F, stop conditions, related-spec context). The
agent orchestrates the loop itself using its built-in Read / Edit /
Write / Bash / Task tools. Treating the feature as a prompt generator
eliminates three layers of code (REST contract bundle, TypeScript
dispatcher, TypeScript orchestrator) without losing functionality.

## D2. Discovery refinement

**Question.** Is the optional second discovery pass — the refinement
round invoked when the initial inventory has visible gaps — part of v1,
or deferred?

**Decision.** Ship v1 with discovery running exactly once. The pattern
document permits up to two discovery rounds; v1 picks one.

**Rationale.** Discovery refinement is an orchestrator-side choice, not
a wire-protocol change. The outer-agent prompt at
`ah-lib/workflows/iterative-planning/outer-agent.md` can opt into a
second discovery round at any later release without touching the REST
contract or the Loop Driver dispatch. Shipping v1 with a single pass
gives us a baseline against which to measure convergence rates;
revisiting refinement after we have real iteration logs is cheaper than
shipping a feature whose trigger conditions we cannot yet calibrate.
See [`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
Introduction (second bullet).

## D3. Iteration-log persistence

**Question.** Is the iteration log persisted alongside the milestone
file by default, or piped to the user only (off-disk)?

**Decision.** Persist alongside the milestone file at
`<output>.iteration-log.md`. IP-M10 owns the writer.

**Rationale.** The iteration log is small (one entry per phase
completion; a converged session produces under a hundred entries) and
the cross-session-resume use case requires it to be on disk. Even
without resume, the log is the artifact a reviewer reads when asking
"why did the planner reject that finding?" — a question a user-only
stream cannot answer after the session ends. The disk cost is bounded
and the analytical value is high. See
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
Introduction (third bullet) and IP-M10 deliverables.

## D4. Provider semantics under iterative mode

**Question.** Do `--service`, `--all`, `--with-agents` retain their
multi-provider fan-out semantics under iterative mode, or does iterative
mode force a single provider for orchestration?

**Decision.** Iterative mode forces a **single orchestrator provider**.
The provider is selected by `--service` (defaulting to the configured
provider). Sub-agent dispatch (discovery, structural review, technical
review) can still target whichever provider the orchestrator has
configured; the constraint is on the orchestrator session, not on the
sub-sessions it spawns.

**Rationale.** Multi-provider review-loop coordination introduces a
class of problems v1 is not yet prepared to solve: divergent token
budgets across providers, asymmetric tool surfaces, and merge logic
when two providers produce contradictory orchestrator decisions. The
single-pass parallel-tracks flags exist precisely because single-pass
planning is read-only fan-out; iterative mode is a stateful loop and
the loop has one mind. Forcing a single provider keeps the
orchestrator's state machine coherent. Sub-agents remain free to use
whichever provider the orchestrator routes them to, so the sub-agent
provider choice is not artificially constrained. See
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
Introduction (fourth bullet).

## D5. Single-pass surface

**Question.** Is the existing single-pass behaviour preserved as
`--iterations=1`, or under a separate flag (`--single-pass`)?

**Decision.** `--iterations=1` is the single-pass mode. No separate
`--single-pass` flag is introduced. The default — invoking `ah plan`
without any `--iterations` flag — is `auto`.

**Rationale.** The flag table in
[`Iterative-Planning.md`](Iterative-Planning.md) already documents
`--iterations {1|auto|N}` as the unified iteration-mode surface. A
parallel `--single-pass` flag would create a second source of truth
for the same setting, and would also force every downstream consumer
(workflow command, REST contract, Loop Driver) to handle both
representations. Folding the single-pass case into the existing flag
keeps the CLI orthogonal: one flag, three modes, no aliases. The
default-behaviour change from "single-pass" to "auto" is documented in
the Composable-Branch-Agent-Workflow notes per IP-M14 deliverables.
See [`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
Introduction (fifth bullet).

## D6. Loop Driver implementation target

_(SUPERSEDED 2026-06-05 — see Architecture revision in
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org).)_

The iterative-planning feature is a _prompt generator_, not a Loop
Driver execution mode. No special target is needed; the standard
task-launch path applies, and the agent (whatever the user picks) runs
the planning workflow itself from the substituted outer-agent prompt.

## D7. `taskExecutor.mode` field shape

_(SUPERSEDED 2026-06-05 — see Architecture revision in
[`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org).)_

No `mode` field is introduced. The architecture revision dropped the
REST-level discriminator entirely; the iterative-planning feature is
a prompt generator and the standard task-creation contract applies
unchanged.

## Cross-references

- [`Iterative-Planning.milestones.org`](../milestones/Iterative-Planning.milestones.org)
  — the milestone plan whose Introduction enumerates the open
  decisions this record closes
- [`Iterative-Planning.md`](Iterative-Planning.md) — the user-facing
  CLI/REST spec these decisions back
- [`Iterative-Planning-Risks.md`](Iterative-Planning-Risks.md) — the
  companion risk register
- [`../../ah-lib/guides/Iterative-Planning-Pattern.md`](../../ah-lib/guides/Iterative-Planning-Pattern.md)
  — the pattern guide whose design these decisions implement
