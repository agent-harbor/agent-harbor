# Designing a loop for this system

This is the shipped loop-design guidance. It is one file with more than one
reader: the `program`-mode authoring prompt splices it in verbatim, and the
transparent-mode Manager is handed it as harness context. It is deliberately not
an API reference — a capability list tells you what is _legal_, and almost every
mistake below is legal. It tells you which of two legal designs is wrong.

## Choose, then adapt, then author — in that order

1. **Choose.** Look through `loops/` for a shipped loop that already fits. If one
   does, run it. That is a complete answer and the best one.
2. **Adapt.** If none fits exactly, take the closest and change what the task
   actually requires — the phase list, the lens set, the stopping rule.
3. **Author.** Only if no shipped shape is close should you write a new loop, and
   then you write it out of the same pieces the shipped ones are built from.

Framing this as authoring-from-scratch is the mistake. The shipped loops encode
decisions — the convergence gate, role assignment, the feedback hand-off, the
closure gate — that a from-scratch loop tends to omit, precisely because their
absence is invisible until a campaign has been running for hours.

## The shipped loops, by shape

These are not documentation samples. They are the loops the loop-mode matrix
tests, and they are themselves SDK consumers — `loops/ask.ts` calls `sdk.ask`,
`loops/milestone-execution.ts`'s phases are `spawnSession` calls — so they cannot
drift from the surface they demonstrate. Read them before you write anything.

| Shape               | Read                                                       | What it shows                                                                                                            |
| ------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| **single-shot**     | `loops/subcommands/spec-apply-findings.ts`                 | one session, one job, done. No loop at all. The right answer far more often than it is chosen.                           |
| **curated-backlog** | `loops/rigid/research.ts`, `loops/agentic/implement.ts`    | a worklist that the work itself extends; each pass reads the current state from disk and a pass that adds nothing halts. |
| **review-fan-out**  | `loops/milestone-execution.ts`, `loops/rigid/implement.ts` | implement → coordinate → N independent reviewers in parallel → supervisor, and the closure gate that has the last word.  |
| **research-first**  | `loops/rigid/spec-new.ts`, `loops/refinement.ts`           | discovery before commitment, then rounds against a durable ledger and a normative convergence gate.                      |

**This set is not exhaustive and a novel shape is permitted.** It is listed
because a shape that is absent from `loops/` is a shape an authored loop will
almost never have — the same worked examples that make you effective also make
you converge on them. If the task genuinely wants a shape that is not here, write
it, and say in a comment why none of the four fitted.

## Express the plan as a graph, not as control flow

The Manager is stateless across invocations by design; a long-horizon loop _will_
be restarted. A plan held in a JavaScript call stack — `await`, `Promise.all` —
does not survive that, and a restarted campaign then re-runs work it had already
finished. A plan expressed as data does survive it.

So build a `TaskGraph` and hand it to `sdk.putGraph(graph)`. Nodes carry `id`,
`role`, `prompt`, `dependsOn`, `outputSchema`, `onFailure`. `dependsOn` is both
the ordering constraint and the data binding: a node's prompt template sees
`inputs.<depId>` bound to that dependency's validated `result`. Iteration is
expressed by submitting a _new_ graph for the next round, not by a cycle — a
cycle is refused at submission.

## The default is `pipeline`, and here is the reason

**Default to `sdk.pipeline`. Reach for `sdk.parallel` only when a stage genuinely
needs every prior result at once.**

The reason is wall-clock, not taste, and you need it because a default with no
reason gets overridden on taste. Sub-session durations vary by an order of
magnitude — a trivial milestone and a hard one are not the same job — so a
barrier between two stages costs the difference between the fastest and the
slowest item in the round, and it costs that _per stage, per round_. Under
`pipeline`, item A can be in review while item B is still implementing. Under a
barrier, A waits for B for no reason anyone can name afterwards.

A barrier earns its cost when the next stage is a genuine join: deduplicating
findings _across_ reviewers before verification, or an early exit that depends on
the total count being zero. Those are real. They are also rare.

### The three arguments that actually produce a wrong barrier

Stated as they get thought, because you will recognise your own reasoning in a
way you will not recognise an abstract rule:

- **"I need to flatten the results first."** You do not. You need each item's
  result at that item's next stage, which is what `dependsOn` already gives you.
  Flattening is a shape you reached for because arrays are easy to think about,
  and it is the single most common reason a barrier gets written.
- **"The stages are conceptually separate."** They are — conceptually. The
  scheduler does not schedule concepts. Two stages being separate ideas is not a
  data dependency between all of one and all of the other.
- **"It is cleaner code."** A `Promise.all` followed by a `map` does read more
  cleanly than a per-item chain. It is also the version that makes the campaign
  take `max(a) + max(b)` instead of `max(a + b)`, and nobody reading the log six
  hours later will be able to see why it was slow.

### The smell test

Match your draft against this shape:

```ts
const implemented = await Promise.all(items.map(runImplementation)); // parallel
const reviewable = implemented.map(toReviewInput); //                  pure transform
const reviewed = await Promise.all(reviewable.map(runReview)); //      parallel
```

A `parallel`, then a **pure** transform, then another `parallel`. If the middle
step touches only one item at a time — a rename, a reshape, a per-item prompt —
then it is not a join and the barrier is accidental. **Rewrite it as one
`sdk.pipeline(items, implStage, reviewStage)` call**, which emits per-item edges
and no cross-item edge at all.

The counter-case, which you should keep as a barrier, looks different: the middle
step reads _across_ items — a dedup, a total, a ranking — and could not be
written per item.

## Two things that are true of task graphs elsewhere and false here

This graph looks enough like Airflow's, Temporal's, or a CI job graph that you
will import their assumptions. Two of those do not hold here, and both fail
**silently** — nothing errors, the run just becomes wrong.

### 1. A node is NOT a pure function of its inputs

Nodes are agent sessions that mutate a shared workspace. Two nodes with no edge
between them are therefore not necessarily safe to run concurrently even though
the graph says nothing forbids it: they may edit the same files. Independence in
the graph means **no data dependency**, not **no interference**.

Nodes that must not overlap need an edge even when neither reads the other's
`result` — the edge is the only ordering primitive there is. (Where the runtime
gives each session its own snapshot the interference disappears, which is exactly
why the `runtime` the task was created with changes what is safe to fan out.)

### 2. A retry is NOT free

`onFailure: "retry"` re-runs a session that may already have pushed a commit,
opened a pull request, published a release, or sent a notification — side effects
that live outside the graph and that the retry does not undo. The second attempt
repeats them.

So: `retry` is correct for a node whose only output is its `result` — review,
triage, research, a verdict. It is wrong for a node that acts on the world. A
node that acts outward keeps the default `onFailure: "fail"` and lets the Manager
decide, which is a decision with context the scheduler does not have. **The
mistake is invisible until the second push**, which is why this is the one to get
right on the first draft rather than the first incident.

## Quality patterns, and the failure each one answers

Name them when you use them, so a reader can see which failure the design is
defending against.

- **Adversarial verify, with a refute-by-default prior.** Prompt a verifier to
  _find what is wrong_, not to _confirm_ or to _agree_. The failure this answers:
  identically-prompted verifiers produce correlated errors, so their agreement is
  nearly uninformative — N confirming verifiers look like rigor and are worth
  much less than one that was asked to break the thing. `workflows/spec-refinement/frame-challenge.md`
  is the shipped form of this lens.
- **Perspective-diverse verifiers.** Give each verifier a different lens when a
  finding can fail in more than one way — correctness, security, cost,
  operability. The failure this answers: two verifiers behind the same prompt (or
  the same model) share a blind spot, and a clean round from them is evidence
  about the prompt rather than about the work. `loops/refinement.ts`'s
  `DEFAULT_REVIEWER_LENSES` and its `warnIfCorrelatedRoster` warning are the
  shipped form.
- **Loop until dry.** When the size of the work is unknown, keep going until a
  pass produces nothing new, rather than running a fixed number of passes. The
  failure this answers: a fixed count silently misses the tail, and the tail is
  where the interesting items are. `loops/rigid/research.ts` halts on the first
  pass that adds no feature rather than burning the remaining budget.
- **No silent caps.** Any bounded pass must log what it dropped and why. The
  failure this answers: "top 10 findings" read six hours later is indistinguishable
  from "all of the findings", and a decision gets taken on a truncated list that
  nobody knew was truncated. If you cap, say so in the output. `loops/utils.ts`'s
  `readContextDir` is the shipped form: when it hits its byte budget it emits
  `(omitted: context budget reached)` into the prompt itself, so the agent
  reading it knows the context is partial.

## The rules a loop does not get to break

1. **It never writes `:status:` itself.** A milestone is closed by
   `ah milestone complete` and by nothing else, because that is what runs the lint
   and completion gates. A refusal is the signal to keep working, never to edit
   the file into agreement.
2. **It terminates.** Every loop has an explicit bound, and it exits non-zero
   when the work did not close, so the campaign reports the truth.
3. **It is deterministic in shape.** Judgement belongs in the agent turns the
   loop dispatches, not in the control flow; a reader must be able to predict
   what it will do.
4. **It is honest about failure.** A step that failed is reported, not swallowed.
5. **It holds no credential.** Everything is already authenticated through the
   environment the engine exports. A loop that reads, prints, embeds or asks for
   a credential of its own is wrong even when it works.
