# Handoff Prompt — Continue Research (Agentic Coding UX + Competitors)

<!-- cspell:ignore jina opencode -->

You are an engineering/research agent for Agent Harbor.

Primary goal: continue the research pipeline (tweets/blogs/docs/repos) and write durable notes in this worktree.

## Repo

- Worktree: `agent-harbor-research-agentic-ux-competitors`
- Branch: `research-agentic-ux-competitors`

## First steps

1. `git status` (ensure clean)
2. `git pull --rebase` (if needed)
3. Follow `AGENTS.md` + `docs/Research-Methodology.md`

## Output expectations (important)

- For each new source, create:
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.short.md` (≤10 lines)
- For competitor research, update/create: `competitors/<name>.md`.
- Always record provenance: sources inspected + fetch date + repo commit SHA (if OSS).

## New mandatory capture axes

For each serious competitor/post, explicitly capture:

- **Orchestration primitives**: background jobs/subagents, session tree/job graph, cancellation, status/budgets, follow-up queues.
- **Reliability primitives**: anti-halting triggers, timeouts, compaction/recovery, loop/stall detection, verifiers.

## Chat behavior (user preference)

When presenting a new note in chat:

1. Include the TL;DR (prefer `*.short.md`).
2. Ask **2–3** targeted follow-up questions in chat only (don’t add them to the note files).
   - ≥1 product direction/priorities question.
   - ≥1 validation/what-to-check-next question.

## Source collection tips

- Prefer primary docs + repos over commentary.
- Use `https://r.jina.ai/https://…` for HTML → Markdown extraction.
- If behind login (X/Twitter), capture screenshot text so the note remains reproducible.

## Hygiene

- Commit + push frequently.
- Use heredoc commit messages (`git commit -F - <<'EOF' … EOF`) with conventional commits + non-empty scope.
- Avoid committing temp artifacts (e.g. `mutants.out/`).
