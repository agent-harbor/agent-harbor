# Sean Goedecke: “If you are good at code review, you will be good at using AI agents” — Implications for Agent Harbor

<!-- cspell:ignore Goedecke -->

Source: <https://www.seangoedecke.com/ai-agents-and-code-review/>

This note summarizes Sean Goedecke’s argument that “using agentic coding tools is largely code review”, then maps it to Agent Harbor’s harness/product direction (long-horizon autonomy, verification, time-travel, and review UX).

## What the post says (post-first)

### Core claim: “Using AI agents correctly is reviewing code”

Goedecke’s main thesis is:

- LLM coding agents are good at producing _a lot_ of code quickly, but lack the judgement of a competent engineer.
- Left unsupervised, they commit to **bad design decisions** and “do a lot of work to make an early idea work”.
- Therefore, “being good at AI agents” is largely the same skill as **being good at code review**.

### AI agents fail by over-committing to bad design

Two concrete examples from the post:

- In a PWA project, the agent tried hard to reverse-engineer/scrape a UI to reconstruct data, but there was a simpler source of the raw data; the author’s intervention prevented wasted effort.
- In an app with parallel “background” work, both Codex and Claude Code tried to build a full background-job infrastructure (job entities, polling, etc.) when a simpler non-blocking frontend request would do.

The pattern described: agents default toward “build a system” and will happily sink time/tokens into it unless pushed toward simplicity.

### Why “vibe coding” stalls (the cost of bad architecture compounds)

He argues pure “vibe coding” doesn’t produce many useful apps because:

- If you can’t detect when the agent is going down the wrong track, the system accrues “time, tokens, and codebase complexity”.
- Once enough complexity accumulates, the codebase becomes too hard for the agent to reason about and progress halts.

### Good code review is structural, not line-by-line

He frames working with agents as similar to managing enthusiastic juniors:

- Juniors (and agents) will dive into an early idea and try to make it work by effort.
- The team’s job is to redirect toward a better approach.

His key code-review principle:

- The biggest mistake in code review is focusing only on “the code that was written”, not “the code that _could have been_ written”.
- Strong reviews bring in broader codebase context and often make diffs shorter by reusing existing systems and avoiding new infrastructure.

He claims two anti-patterns map directly to poor agent use:

- **Nitpicking reviewers** will focus on local edits while missing architectural dead ends.
- **Rubber-stamp reviewers** will trust the agent too much (works with competent peers, fails with juniors/agents).

### “Centaur chess” is the dominant programming model (for now)

He concludes we’re not at “ask for anything and get it” AI yet; instead:

- The effective mode is “centaur chess”: a skilled human paired with an AI assistant.
- Better code-review judgement → better ability to supervise and steer agentic coding tools.

## Mapping to Agent Harbor

### Alignment: AH is building scaffolding for “centaur chess at scale”

Goedecke’s post reinforces that long-horizon success is limited by:

- architectural drift,
- compounding complexity,
- and insufficient review/verification.

Agent Harbor’s thesis (sandboxed autonomy + artifacts + time-travel) provides infrastructure for long runs, but the post emphasizes an additional bottleneck: **review quality** and “structural” intervention.

### Gap/opportunity: productize “structural review” as a harness phase

Concrete AH directions implied by the post:

- Make a “review packet” artifact (diff summary + file ordering + risk hotspots + simpler-alternative proposals) to support structural review before more code is generated.
- Add explicit workflow gates that bias toward simplicity:
  - “Is there an existing subsystem that already does this?”
  - “What’s the smallest viable change?”
  - “Can we remove a component instead of adding one?”
- Encode the idea that the user’s real job is _review_, not _typing_:
  - make it easy to fork/revert when the agent starts building the wrong system,
  - make it cheap to run alternative approaches in parallel (best-of-N) and choose the simplest verified solution.

### Risk: “tests pass” is not sufficient for architecture quality

The post’s framing implicitly challenges a strict “tests are the spec” worldview:

- A solution can pass tests and still be overbuilt or fragile.
- Long-horizon success depends on preventing “complexity debt” that later breaks the agent’s ability to proceed.

This suggests AH should treat “architecture health” as a first-class concern in harness design (review agent, design checkpoints, and enforceable simplicity rules), even when unit tests are green.

## Competitive read

- This is not a competitor; it’s a high-signal workflow post about _how_ to use coding agents.
- Classification: `app-layer` (workflow/harness guidance).

## Actionable takeaways for Agent Harbor

- Treat “review” as a first-class workflow stage (writer → reviewer → fixer → verify), with UI/artifacts optimized for structural review.
- Add “simplicity gates” that force the agent (and the human) to consider alternatives to new infrastructure.
- Reduce the cost of steering: fast fork/revert + parallel candidates + verification-driven selection.
