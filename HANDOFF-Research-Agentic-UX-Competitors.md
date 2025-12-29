# Handoff — Research: Agentic Coding UX + Competitors

<!-- cspell:ignore askuserquestiontool jina numman opencode Sisyphus terragon terragonlabs trq212 steipete -->

This handoff is for continuing research work in this worktree and on this branch.

## Repo state

- Worktree: `agent-harbor-research-agentic-ux-competitors`
- Branch: `research-agentic-ux-competitors`
- Remote: `origin/research-agentic-ux-competitors`

## Ground rules (must follow)

- Process is canonical in `docs/Research-Methodology.md`.
- When presenting a new research/competitor note in chat:
  - ALWAYS include the TL;DR (prefer `*.short.md`).
  - Then ask **2–3** targeted follow-up questions **in chat only** (don’t write them into the note files). See `AGENTS.md`.
- Commit messages must use heredoc syntax and conventional commits with a non-empty scope.
- Don’t leave junk artifacts staged (e.g. `mutants.out/`); remove them before committing.

## Where research artifacts live

- Agentic coding UX posts / threads:
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.short.md`
- Competitors / adjacent products (living notes): `competitors/<name>.md`

## What to capture (new emphasis)

The methodology now explicitly calls out two high-signal axes. Capture both for every serious competitor/post:

- **Orchestration primitives**: background jobs/subagents, session tree/job graph, cancellation, status, budgets, follow-up queues.
- **Reliability primitives**: anti-halting triggers, timeouts, compaction/recovery, loop detection, verifiers.

## Operational loop (repeat per source)

1. Collect sources (prefer primary docs/repos); if behind login (X/paywall), save screenshot text or use `https://r.jina.ai/https://…`.
2. Write a long note + short TL;DR note (≤10 lines).
3. Record provenance (sources, fetch date, repo commit SHA if applicable).
4. Commit + push frequently; let pre-commit hooks enforce formatting/lints.

## Recent high-signal notes (starting points)

- oh-my-opencode deep dive (job graph + todo-based anti-halting):
  - `research/2025-12-22-numman-oh-my-opencode-vs-agent-harbor.md`
  - `research/2025-12-22-numman-oh-my-opencode-vs-agent-harbor.short.md`
- Spec-first “interview → spec → execute” workflow (`AskUserQuestionTool` pattern):
  - `research/2025-12-29-trq212-claude-code-spec-interview-askuserquestiontool-vs-agent-harbor.md`
- “Just talk to it” parallel-session workflow + blast-radius steering:
  - `research/2025-12-29-steipete-just-talk-to-it-vs-agent-harbor.md`

## Current open threads / suggested next tasks

- Extend competitor coverage of **job graphs + anti-halting**:
  - Conductor (`competitors/conductor.md`): worktrees + checkpoints + “spotlight testing”.
  - Terragon (`competitors/terragonlabs.md`): cloud sandboxes, task follow-ups, git checkpointing.
  - OpenCode (`competitors/opencode.md`): permissions + session fork/revert + plugin surface.
- Continue ingesting agentic UX posts into `research/` and optionally keep synthesis current:
  - `research/2025-12-29-agentic-coding-frontier-synthesis.md`

## Practical gotchas

- Pre-commit failures most commonly come from:
  - Markdown bare URLs → wrap as `<https://...>`
  - New proper nouns → add `<!-- cspell:ignore ... -->` to the note
