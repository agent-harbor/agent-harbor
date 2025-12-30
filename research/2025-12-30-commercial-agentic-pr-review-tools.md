<!-- cspell:ignore Bugbot CodeRabbit Codebase-aware coderabbitai Greptile Graphite MCP TrueSkill uibench -->

# Commercial Agentic PR Review Tools — Core Ideas (Graphite, CodeRabbit, Greptile)

Date: 2025-12-30

## Scope

This memo extracts the **core business ideas** and **core technical primitives** that make modern commercial “agentic code review” products work, focusing on PR-native workflows and “review as verification”.

It intentionally does **not** attempt a full competitor profile per company (those live under `competitors/`).

## Sources inspected (fetched 2025-12-30)

- Graphite: <https://graphite.com/docs/ai-reviews>, <https://graphite.com/docs/graphite-chat>, <https://graphite.com/docs/background-agents>, <https://graphite.com/docs/gt-mcp>, <https://graphite.com/docs/code-indexing>
- CodeRabbit: <https://docs.coderabbit.ai/overview/introduction>, <https://docs.coderabbit.ai/pr-reviews/pre-merge-checks>, <https://docs.coderabbit.ai/guides/review-instructions>, <https://docs.coderabbit.ai/tools>, <https://docs.coderabbit.ai/integrations/knowledge-base>
- Greptile: <https://www.greptile.com/docs/introduction>, <https://www.greptile.com/docs/how-greptile-works/graph-based-codebase-context>, <https://www.greptile.com/docs/how-greptile-works/memory-and-learning>, <https://www.greptile.com/docs/how-greptile-works/nitpicks>, <https://www.greptile.com/docs/code-review-bot/greptile-json>, <https://www.greptile.com/benchmarks>

Related internal notes:

- `competitors/graphite.md:1`
- `competitors/coderabbit.md:1`
- `competitors/greptile.md:1`

## Core business ideas (what makes these products “work” commercially)

### 1) “Review is the AI bottleneck”

All three tools pitch the same macro story:

- AI makes code generation faster.
- Therefore, PRs get larger/denser.
- Therefore, the bottleneck shifts to review/merge/verification throughput.

This framing justifies a new line item (AI review) even for teams already paying for AI coding agents.

### 2) PRs are the product surface (artifact boundary)

The operational bet is that **PRs are the universal control point**:

- It’s where teams already enforce “done-ness” (review, CI, approvals).
- It has a stable artifact boundary (diff + comments + checks).
- It’s compatible with human oversight and audit requirements.

Even “background agents” (Graphite) still funnel work into a PR for review.

### 3) Monetize via “noise control” + governance

Once you can generate review comments, the durable value is:

- reducing false positives (trust),
- enforcing team-specific rules (governance),
- and making the agent’s behavior tunable/observable (ops).

These are the features that typically sit behind paid tiers / enterprise plans.

## Core technical ideas (what makes the tech “work”)

### 1) Codebase context: indexing/graphs vs “diff-only” review

“Codebase-aware” review is implemented as **retrieval infrastructure**:

- Graphite: optional code indexing to avoid GitHub API rate limits and improve responsiveness.
- Greptile: build and query a “complete codebase graph” for impact analysis + pattern matching.
- CodeRabbit: a “code graph” concept plus multiple context sources (rules files, learnings, tools, MCP).

In practice, these products are selling **a code index + retrieval policy** wrapped in PR UX.

### 2) “Deterministic verifiers” bundled into the agent loop

To make LLM feedback actionably trustworthy, products lean on verifiers:

- CodeRabbit runs “40+ linters/SAST tools” in a sandbox and surfaces structured output + 1-click fixes.
- CodeRabbit “pre-merge checks” formalize checks that can return pass/fail/inconclusive and (optionally) gate merges.

This is the same “verifiers become the product” thesis as the OSS memo, but packaged as an integrated SaaS.

### 3) Rules systems that scale: from English → structured rules

Commercial tools expose multiple “rule tiers”:

- Natural-language “custom rules / instructions” (low friction).
- Repo-file rules (style guides, policy docs).
- Structured rule languages (higher power / lower ambiguity).

The most concrete “structured rules” example in our sources is CodeRabbit’s AST-based instructions using `ast-grep` rule packs + packages (see `competitors/coderabbit.md:1`).

### 4) Learning loops as noise suppression (ops, not research)

“Learning” is positioned as a pragmatic noise filter:

- Greptile explicitly uses PR reactions + commit-diff analysis (“was it acted on?”) to suppress recurring nitpicks while never suppressing critical issue classes.
- CodeRabbit captures “learnings” via `@coderabbitai` feedback and applies them in future reviews, including cross-repo learning at org scope.

This is less about frontier RL, and more about turning **reviewer feedback into a configuration substrate**.

### 5) MCP as “context bus” + “action bus”

Two patterns show up:

- Ingestion: CodeRabbit acts as an MCP client to pull external context into reviews/chat.
- Actuation: Greptile documents using GitHub’s MCP server to fetch Greptile comments and have an AI editor implement + resolve them.

The underlying idea is that **PR review tools become orchestrators** for enterprise knowledge and for fix workflows.

## Practical comparisons (what differs)

- **Graphite** leans into PR workflow platform primitives: stacking, merge queue, PR chat, and background agents, plus code indexing for reliability (`competitors/graphite.md:1`).
- **CodeRabbit** leans into “verification packs”: AST rules via `ast-grep`, pre-merge checks, and many third-party verifiers with 1-click fixes (`competitors/coderabbit.md:1`).
- **Greptile** leans into “retrieval depth + learning”: code graph retrieval, pattern repos, and a published benchmark narrative (`competitors/greptile.md:1`).

## Open questions / what to validate next

- Which “codebase-aware” claims are backed by persistent indexing vs on-demand fetch, and what is the retention/deletion model?
- Which tools are actually **read-only** vs can write/apply fixes directly, and what approvals/audit logs exist for those actions?
- For benchmark claims (e.g., Greptile’s): how sensitive are results to PR selection, tool configuration, and definition of “caught”?
