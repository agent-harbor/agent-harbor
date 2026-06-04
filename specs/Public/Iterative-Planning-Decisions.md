# Iterative Planning — Decision Record

This document records the design decisions taken at scope-freeze time for
the iterative-planning feature (`ah plan`). Each decision answers a single
open question raised in the Introduction of
[`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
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

**Question.** Does the iterative-planning execution mode live inside the
existing `taskExecutor.engine = "agent-harbor"` (the TypeScript Loop
Driver) or does it warrant a new `engine` value?

**Decision.** Extend the existing `agent-harbor` engine with a new
`mode` discriminator (`mode: "iterative-planning"`). No new engine value
is introduced.

**Rationale.** The dispatch shape of an iterative-planning session is
identical to any other agent-harbor task: a single orchestrator session
spawns sub-sessions through `POST /api/v1/tasks/{id}/sub-sessions`. The
only thing that differs is which prompt templates the orchestrator runs
and how the convergence logic decides when to stop. Adding a new engine
value would duplicate the engine selection plumbing in
`crates/ah-rest-api-contract`, the manager-harness alias logic, and the
Loop Driver bootstrap — three layers of code, none of which need
duplicating to serve a mode that just selects different prompts. A
discriminator field is the minimal-surface change that preserves
backward compatibility for every existing `agent-harbor` caller. See
[`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
Introduction (first bullet under "Open decisions to close in IP-M0").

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
See [`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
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
[`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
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
[`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
Introduction (fourth bullet).

## D5. Single-pass surface

**Question.** Is the existing single-pass behaviour preserved as
`--iteration=1`, or under a separate flag (`--single-pass`)?

**Decision.** `--iteration=1` is the single-pass mode. No separate
`--single-pass` flag is introduced. The default — invoking `ah plan`
without any `--iteration` flag — is `auto`.

**Rationale.** The flag table in
[`Iterative-Planning.md`](Iterative-Planning.md) already documents
`--iteration {1|auto|N}` as the unified iteration-mode surface. A
parallel `--single-pass` flag would create a second source of truth
for the same setting, and would also force every downstream consumer
(workflow command, REST contract, Loop Driver) to handle both
representations. Folding the single-pass case into the existing flag
keeps the CLI orthogonal: one flag, three modes, no aliases. The
default-behaviour change from "single-pass" to "auto" is documented in
the Composable-Branch-Agent-Workflow notes per IP-M14 deliverables.
See [`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
Introduction (fifth bullet).

## D6. Loop Driver implementation target

**Question.** Which Loop Driver implementation gets the
iterative-planning mode — the TypeScript `packages/loop-driver/` or the
Rust `crates/loop-driver-poc/`?

**Decision.** `packages/loop-driver/` (the TypeScript Loop Driver) is
the implementation target. `crates/loop-driver-poc/` is **out of
scope** for the iterative-planning campaign.

**Rationale.** The Rust `loop-driver-poc` is a Phase-1 proof-of-concept
that proved the ACP-based dispatch loop works against opencode-local;
Phase 2 (M7–M16 of
[`Long-Horizon-Loop-Driver.plan.org`](Long-Horizon-Loop-Driver.plan.org))
moved the production driver to TypeScript on top of the REST API. New
execution modes land on the production driver, not the historical PoC.
Recording this here so IP-M6 has a single, unambiguous target and so
no contributor accidentally ports the iterative-planning logic into a
binary that is not on the production path. See
[`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
Introduction (sixth bullet) and IP-M6 deliverables.

## D7. `taskExecutor.mode` field shape

**Question.** Where in the `taskExecutor` object does the `mode` field
live, and which `engine` values may carry it?

**Decision.** Add `mode: string` as a **new top-level field on the
`taskExecutor` object**, valid **only when `engine = "agent-harbor"`**.
The REST validator rejects requests where `mode` is set with any
other engine value (`native`, `manager-harness`) with HTTP 400.

**Rationale.** `mode` is a discriminator that selects between
loop-driver execution flavours, so it belongs next to `engine` and not
nested under `iterativePlanning` (where its presence would imply a
circular definition: the bundle that is keyed off `mode` cannot itself
host `mode`). The `native` engine spawns agents directly and has no
loop-driver-side modes to select between; the `manager-harness` engine
routes through its own coordinator, which has its own (future)
analogue of `mode` but does not consume the iterative-planning value.
Restricting `mode` to `agent-harbor` keeps the existing
`engine` / `nodejsInterpreter` surface unchanged for the other two
engines, so backward compatibility is preserved at the field-shape
level (existing requests without `mode` continue to work) and at the
semantics level (existing engine values do not gain new behaviour).
See [`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
Introduction (seventh bullet) and IP-M5 deliverables.

## Cross-references

- [`Iterative-Planning.milestones.org`](Iterative-Planning.milestones.org)
  — the milestone plan whose Introduction enumerates the open
  decisions this record closes
- [`Iterative-Planning.md`](Iterative-Planning.md) — the user-facing
  CLI/REST spec these decisions back
- [`Iterative-Planning-Risks.md`](Iterative-Planning-Risks.md) — the
  companion risk register
- [`../../ah-lib/guides/Iterative-Planning-Pattern.md`](../../ah-lib/guides/Iterative-Planning-Pattern.md)
  — the pattern guide whose design these decisions implement
