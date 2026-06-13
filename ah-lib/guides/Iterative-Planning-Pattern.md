# Iterative Planning Pattern

This guide documents the pattern that backs the `ah plan` command. It
describes how a planning agent converges from a free-form goal into a clean
milestone file through one or more rounds of independent review, and why the
pattern is structured the way it is.

The pattern is general. The artifact it produces is specific to this
codebase — a `.milestones.org` file conforming to the format specification
at `ah-lib/specs/Milestones-Files.md` — but the orchestration shape applies
to any planning task where the deliverable is a structured artifact that
multiple downstream consumers will read.

## Why iterative

A plan that goes straight from "user goal" to "committed artifact" without
review consistently fails in three predictable ways:

1. **The plan invents things.** Interfaces, files, line numbers, and
   integrations that sound plausible but do not exist in the codebase. A
   downstream implementer reads the milestone, looks for the cited symbol,
   does not find it, and either reimplements something else or asks the
   author whose memory of the planning session has already faded.
2. **The plan reflects the planner's wishful narrative.** Without an
   adversarial reader, the plan trends toward the planner's idea of how
   things should work rather than how they actually do. The first
   implementer hits the gap.
3. **The plan misses dependencies that already exist.** A milestone that
   builds on work the codebase already contains is wasted scope; a
   milestone that omits a dependency the codebase does not yet contain is
   a hidden blocker.

Independent review catches all three classes. The reviewer has not read
the same source material in the same order as the planner; they have not
already accepted the planner's mental model; they will trip over the gap
the planner stepped over without noticing.

## Why two reviewers, not one

A single reviewer rated highly on the wrong axis lets the wrong issues
through. Splitting the review into two concerns — **structural** (does the
file conform to the format) and **technical** (does the content match
ground truth) — gives each reviewer a clear axis and avoids cross-pollution.

The split also prevents a common failure mode where a reviewer who notices
a factual error stops looking for format issues, or vice versa. Each
reviewer sees only their domain and runs it to exhaustion.

The two reviewers run in parallel, on the same file, with no shared
context. Their reports are merged by the orchestrator, not by either
reviewer. This makes them independent: a structural finding cannot
displace a technical finding from the report, and a technical finding
cannot be vetoed by a structural reviewer who happens to disagree.

## Why discovery first

Drafting a plan from prior knowledge — even when the planner is familiar
with the codebase — is the single largest source of invented facts.
Memories of file paths, line numbers, function signatures, and prior
decisions decay; the codebase moves; what was true last quarter is not
necessarily true now.

A discovery sub-agent reads the repository in the present tense and
produces an inventory the planner draws from. The inventory becomes the
load-bearing source of truth for the draft. Anything the planner wants to
cite that does not appear in the inventory must be re-grounded by reading
the file itself.

The discipline is cheap (one sub-agent dispatch, one report under 2000
words) and the savings are large (downstream review iterations stay focused
on legitimate disagreements rather than on cleaning up invented facts).

## Why trust-but-verify the reviewers

Reviewer reports are inputs, not commands. Reviewers occasionally:

- Cite line numbers that drifted since they were read by some earlier
  party
- Propagate a finding from a prior iteration without rechecking it
- Misread the surrounding context of a quoted line
- Apply a rule the format spec does not actually state

The orchestrator must verify any _load-bearing_ factual claim before
propagating it into the milestone file. The cost of a five-second grep is
much lower than the cost of writing a wrong citation into an artifact that
twelve implementers will read. Disagreements with a reviewer are recorded
in the iteration log so a future reviewer can see the reasoning instead of
re-litigating it.

## Why a final review pass after the last fix

The last batch of fixes can introduce new issues that no reviewer has yet
seen. Without a final review-only pass, the loop terminates on the most
optimistic possible state: "the prior reviewer said clean, my fix should
also be clean."

A final review-only pass costs one extra sub-agent dispatch per session.
Skipping it costs an artifact that may be wrong in ways that only emerge
during implementation.

The final pass is review-only, not review-then-fix. If it finds new issues,
those issues are appended to the milestone file's "Known issues" section
rather than being silently fixed. This keeps the loop bounded and makes
the unresolved state visible to consumers.

## Iteration budgets

Three modes are supported:

- **`1` (one-shot)**: Draft only. No review. Useful when the planner wants
  to see what shape a plan would take, intends to iterate manually, or is
  exercising the pipeline. Cheapest mode; lowest assurance.
- **`auto`**: Loop until both reviewers report clean, with a safety cap.
  Useful when the deliverable will be acted on without further human
  refinement. Most expensive in tokens but produces the most converged
  artifact.
- **`<N>` (fixed)**: N review-and-fix cycles, then one final review-only
  pass. Useful when the user wants a predictable budget. Bounded cost.

The safety cap on `auto` exists because reviewer convergence is not
guaranteed: a reviewer can find a new issue every iteration on a plan with
genuinely contested decisions. The cap (default 5) prevents the loop from
running indefinitely. When the cap fires, any unresolved findings are
appended to the milestone file as "Known issues" so the consumer sees the
contested state.

A separate stop condition fires when the same unresolved finding appears
twice in a row from the same reviewer: the orchestrator records the
contested decision, sides with the verified ground truth, and exits the
loop. This prevents a single contested item from holding the whole session
hostage.

## What this pattern is NOT for

- **One-off questions.** If the user wants to ask "is X a good idea?", a
  single agent answer is the right call, not this pipeline.
- **Code changes.** This pipeline produces a plan, not code. The plan is
  consumed by separate sessions (the existing milestone-execution
  workflow) that implement the deliverables.
- **Research-only tasks.** If the user wants a survey of a topic without
  a structured plan as output, run a research agent directly.
- **Critical-path artifacts with no review tolerance.** A milestone file
  is one input among many to an implementer; this pipeline is calibrated
  for that. A document where a single error can cause catastrophic
  downstream harm (legal contracts, safety-critical code) needs more
  rigorous review than two sub-agents.

## How the pattern composes with the rest of the system

- The artifact (`.milestones.org` file) is the input to the
  long-horizon-task-execution loop documented at
  `specs/Public/Long-Horizon-Task-Execution.md`. The Manager Agent reads
  the milestone file and dispatches implementation sub-agents per
  milestone.
- The structural review uses the same format spec
  (`ah-lib/specs/Milestones-Files.md`) that the `ah lint` command
  enforces, so a plan that exits the loop cleanly will also pass
  `ah lint`.
- Discovery is independent per session. The pattern does not maintain a
  cross-session memory of "what we found last time" — the cost of
  re-discovery is low and the cost of acting on stale discovery is
  high.

## Operational notes

- **Token budget**: A typical `auto` session at safety-cap 5 dispatches
  one discovery sub-agent, ten review sub-agents (5 iterations × 2
  reviewers), and one final review. Token consumption is dominated by the
  reviewers re-reading the milestone file each pass; the milestone file
  itself is the largest input.
- **Latency**: Reviewer passes run in parallel within an iteration; the
  bottleneck is the slowest reviewer. Discovery is sequential; the file
  is updated between iterations.
- **Failure modes**:
  - _Reviewer hallucination_ — mitigated by trust-but-verify discipline
    and by the structural reviewer being grounded in a hard format
    spec.
  - _Planner overconfidence_ — mitigated by discovery-first.
  - _Loop non-termination_ — mitigated by safety cap + same-finding-twice
    stop.
- **Recovery**: If the orchestrator crashes mid-session, the iteration
  log on disk (alongside the milestone file) lets a fresh orchestrator
  resume from the last completed phase.

## Tuning

The default safety cap (5 iterations in `auto` mode) is calibrated for
milestone files with 10–20 milestones and 50–100 verification tests. For
significantly smaller plans the cap can be lowered; for larger ones it
should be raised proportionally. The cap is configurable via the CLI
flag `--max-iterations` and via the workflow-command property
`max_iterations`.

The decision on which reviewer to dispatch first does not matter — both
run in parallel.

The decision on whether to include a "discovery refinement" round (a
second discovery sub-agent dispatched after reading the first inventory
to close gaps) is the orchestrator's call. It usually pays off on goals
that touch areas the orchestrator has no prior context on; it is usually
overkill on small, well-scoped goals.

## See also

- `ah-lib/workflows/iterative-planning/outer-agent.md` — the prompt
  template invoked when `ah plan` runs
- `ah-lib/workflows/iterative-planning/discovery.md` — the discovery
  sub-agent template
- `ah-lib/workflows/iterative-planning/{structural,technical}-review.md`
  — the reviewer templates
- `specs/Public/Iterative-Planning.md` — the `ah plan` CLI / REST API
  surface
- `ah-lib/specs/Milestones-Files.md` — the format spec the artifact
  conforms to
- `specs/Public/Long-Horizon-Task-Execution.md` — the consumer of the
  artifact this pipeline produces
