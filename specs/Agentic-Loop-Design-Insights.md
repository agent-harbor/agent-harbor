# Agentic-Loop Design Insights

Distilled, actionable recommendations — **for agents** — on when to approach a
problem with an **agentic** loop, a **smart** loop, or a **rigid** loop, and how
to scaffold each so it survives contact with reality. Synthesized from the
anecdotes in [Agentic-Loop-Case-Studies/](Agentic-Loop-Case-Studies/); each
recommendation should trace to at least one case study.

This complements the loop-mode _mechanics_ in
[Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) and
`ah implement --loop` — that documents _what the modes are_; this documents _when
to pick which, and what to watch out for_.

## The three modes, in one line each

- **Rigid** — a fixed, hardcoded sequence. Deterministic, cheap, reproducible, no
  judgment. Stop condition is a boolean.
- **Smart** — a fixed loop with a (mostly stateless) manager injecting judgment at
  a few defined decision points. Known shape, bounded judgment.
- **Agentic** — a capable agent drives every step via commands + sub-agents; the
  control flow itself is model-decided. Unknown shape, continuous judgment.

## Decision guide

Pick by asking **"can I write the stop condition and the per-step transitions as
boolean checks?"**

**Use RIGID when:**

- The steps are known and fixed, each independently verifiable, and none require
  judgment (generate a bundle, run one review, lint, apply a known transform,
  commit).
- You want reproducibility and low cost.
- _Signal:_ you can write the stop condition as a boolean.

**Use SMART when:**

- The overall pipeline is fixed, but a few points per iteration need judgment
  (pick the next item, decide pass/fail, choose a branch).
- Judgment is bounded and the shape is known.
- _Signal:_ "a fixed loop, but a reviewer would need to make ~1–3 calls per
  iteration."

**Use AGENTIC when:**

- The work is open-ended, its shape is unknown ahead of time, and progress
  requires continuous judgment.
- **Convergence is a judgment, not a threshold** — e.g. spec refinement, review
  triage, novel debugging, research, "make this design good."
- _Signal:_ you _cannot_ write the stop condition as a boolean; deciding "done"
  requires reading and weighing evidence.

### The governing rule

> **Be agentic at the outer loop; call rigid tools for the sub-steps.**

Do not make the agent _be_ a rigid loop (it will "repeat until quiet" and declare
false victory on open-ended work). Do not make a rigid loop _do_ judgment (it
cannot). The strongest observed pattern is an agentic supervisor whose every
mechanical action is a deterministic, verifiable tool call.

_(Case study: the 2026-07 review program — agentic triage/apply/converge over
rigid `repomix` / `ah ask --private` / lint / commit sub-steps.)_

## Scaffolding every agentic loop needs

The case studies keep re-proving these. An agentic loop without them is fragile,
not because "agentic is wrong" but because the scaffolding is missing.

1. **Checkpoint per unit.** Commit after every milestone / finding-batch.
   Uncommitted multi-hour agentic work is the number-one loss risk.
   _(2026-07: a campaign stalled at a milestone boundary with ~2h of work
   uncommitted.)_
2. **External relaunch watchdog / heartbeat.** Never trust a long agentic run's
   self-continuation. Supervise with short externally-driven steps that relaunch
   on stall or exit. _(2026-07: the driver's self-scheduled "waiters" never
   re-fired; the campaign silently exited.)_ Agent Harbor's watchdog is
   specified in
   [Long-Horizon-Task-Execution.md § Relaunch Watchdog](Long-Horizon-Task-Execution.md#relaunch-watchdog).
3. **Incremental sub-agent commits.** A sub-agent that dies mid-run should leave
   _committed_ partial progress, not a broken uncommitted tree. _(2026-07: two
   sub-agents died on rate limits — one mid-`git commit` — leaving half-applied
   states.)_
4. **Verify "done."** Build/test a sub-agent's output yourself; the claim is not
   evidence. Run the exact CI gate (e.g. `cargo check --all-targets`), not the
   cheaper lib build.
5. **Liveness by process, not mtime.** Long verification steps (large test builds)
   touch no source files and look idle; do not misread them as stalls, and never
   act on a tree a live driver is mid-commit on.
6. **Don't prime the judge.** A triage/verification step told what to expect
   ("mostly already covered") will confirm it. Give it the evidence and let it
   decide. _(2026-07: priming manufactured false convergence.)_
7. **Independent perspectives for any convergence claim.** One model's silence is
   correlated-blind-spot, not soundness. Use ≥2 independent reviewers/framings.
8. **Consolidation counterweight.** Additive-only agentic refinement drifts into
   internal contradiction (new clauses contradict old faster than gaps close).
   Schedule removal/simplification passes and treat a newly-introduced
   contradiction as a **regression**. _(2026-07: additive rounds introduced a
   seat double-charge, a duplicated authority, a twice-defined table.)_

## Anti-patterns (each observed)

- **Rigid loop + "repeat until quiet" on open-ended work** → false convergence.
- **Agentic loop with no checkpointing** → catastrophic loss on stall.
- **Trusting a sub-agent's self-scheduled continuation across hours.**
- **One model's silence read as "the design is sound."**
- **Priming the judge** toward the answer you want.
- **Additive-only refinement** with no consolidation.

## Open questions for future case studies

- Where is **smart** genuinely better than agentic — is there a class of
  "known pipeline, bounded judgment" work where the manager-in-a-fixed-loop wins
  on cost/reliability? (No strong data yet; this session used agentic + rigid
  tools and never needed smart.)
- What is the right **cost ceiling** heuristic for choosing agentic (which fans
  out sub-agents) over a cheaper mode?
- Can the **watchdog + checkpoint** scaffolding be made a first-class part of the
  `--loop agentic` runtime, so every agentic campaign gets it for free?
