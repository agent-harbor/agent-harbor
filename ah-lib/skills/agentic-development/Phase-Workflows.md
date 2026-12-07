# Phase Workflows

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

This page governs the high-level commands that execute a whole lifecycle phase. For
the phases themselves and the gates between them, see
[AI-Development-Guide.md](../../guides/AI-Development-Guide.md).

## Two levels

- **Phase workflows (`ah research`, `ah spec`, `ah plan`, `ah implement`)**:
  autonomous multi-agent campaigns. They orchestrate workspace isolation,
  implementer sessions, multi-lens adversarial review, supervisor gating and
  verification gates.
- **Raw session primitives (`ah branch create`, `ah session new`,
  `ah session prompt`)**: building blocks you drive turn by turn
  ([Sessions](Sessions.md)).

| Need                                | Reach for                             | Why                                                                                         |
| :---------------------------------- | :------------------------------------ | :------------------------------------------------------------------------------------------ |
| Execute a milestone from a plan     | `ah implement M<N>`                   | Built-in implementer + multi-lens review + supervisor gate + automated milestone completion |
| Draft or refine a specification     | `ah spec new` / `refine`              | Multi-reviewer adversarial external design review to the soundness gate                     |
| Discover product or module features | `ah research new` / `refine`          | Multi-provider query fan-out to the completeness gate                                       |
| Break specs into a milestone plan   | `ah plan new` / `refine`              | Dependency analysis and verification mapping to the coherence gate                          |
| Investigate a bug or explore code   | `ah branch create` + `ah session new` | Fast, lightweight, interactive scratchpad without lifecycle ceremony                        |
| Run an ad-hoc custom experiment     | `ah branch create` + `ah session new` | Total control over prompt turns, file inspection, and cleanup                               |

**Do not hand-roll what a phase workflow automates.** Asked to implement milestone
M3 from a plan, run `ah implement M3` rather than creating a branch, prompting an
implementer, prompting a reviewer and wondering how to close the milestone. Reach
for raw sessions for exploratory debugging, one-off experiments and custom
conversations.

The phase commands share one lifecycle shape: **`new`** creates the artifact,
**`refine`** drives it to an objective convergence gate, **`status`** inspects
progress. They are long-running: observe them as described in
[Observing Runs](Observing-Runs.md) and [Notifications](Notifications.md). A
`new` or `implement` run, detached or not, publishes one `session.finished` for the
whole campaign once its report is stored; the reviews inside it publish theirs too,
so act on the one whose id is the run's. `refine` and `consolidate` do not detach
and publish no `session.finished` for the campaign yet (Agent Harbor issue
`2026-12-06-phase-workflow-refine-and-consolidate-runs-take-no-detach-and-publish-no-session-finished-for-the-campaign`):
their foreground exit is the end of the campaign.

## `ah research` — feature discovery to completeness

```sh
ah research new "Build an authenticated multi-tenant billing engine"
ah research refine --facets market,technical,competitive,user
ah research status
```

- **Artifacts**: feature catalog (`specs/<Project>/features/*.org`) + `Feature-Index.org`.
- **Gate**: completeness across independent angles.
- **Ledger**: `.feature-discovery/<project>.milestones.org`.

## `ah spec` — specification drafting to soundness

```sh
ah spec new --from-features specs/my-project/features/
ah spec refine billing-core --reviewers chatgpt,gemini
ah spec status
```

- **Artifacts**: specification documents in `specs/<Project>/*.md` + `Spec-Index.md`.
- **Gate**: soundness across independent review lenses (external design review).
- **Ledger**: `.spec-refinement/<project>.milestones.org`.

## `ah plan` — milestone planning to graph coherence

```sh
ah plan new --from-spec specs/billing/ --from-features specs/billing/features/
ah plan refine --until-converged
ah plan status
```

- **Artifacts**: structured milestone file (`plan.milestones.org` or a wiki directory).
- **Gate**: milestone-graph coherence — dependencies sound, every deliverable
  covered by a verification command, priorities respected.

## `ah implement` — autonomous milestone execution

```sh
ah implement                                    # all pending milestones in plan.milestones.org
ah implement M3 "Focus on non-blocking async sockets and integration tests"
ah implement specs/billing.milestones.org M1-M3 # a range from a specific plan file
ah implement --loop=agentic M3                  # a supervising agent drives the steps (default: rigid)
```

Execution cycle:

1. _Implementer_ produces code changes and tests in an isolated branch.
2. _Multi-lens reviewers_ evaluate the changes concurrently (`Security-Reviewer`,
   `Test-Integrity-Reviewer`, `Architecture-Layering-Reviewer`, …).
3. _Supervisor_ triages findings and requests rework or advances to the gate.
4. _Milestone gate_ runs `ah review milestone <ID> <FILE> --run-tests`: the
   milestone's verification tests and integrity checks, before the milestone closes
   ([ai-workflow.md](../../../specs/CLI/ai-workflow.md)).

## The outer-loop spectrum (`--loop`)

| Mode      | Control flow                                                                                                                                              |
| :-------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rigid`   | Hard-coded implement → review → supervisor pipeline; deterministic, lowest cost (default for `ah implement`)                                              |
| `smart`   | The rigid pipeline plus a stateless Manager agent injecting tactical decisions between rounds                                                             |
| `agentic` | An autonomous supervising agent drives every step live with `ah` CLI tools and subagents (default for `refine`)                                           |
| `program` | Scaffolds a runnable TypeScript project in `.ah/program-authoring/` implementing the AI Development Guide as code, to inspect or customize before running |
