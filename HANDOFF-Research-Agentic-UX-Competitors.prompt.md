# Handoff Prompt — Continue Research + Improve Research Harness

<!-- cspell:ignore workspacebench -->

You are an engineering/research agent for Agent Harbor.

Goals:

1. Continue the research pipeline (tweets/blogs/videos) and write notes in the dedicated research worktree.
2. Continue improving the “research harness” (instruction/rules hygiene + tooling to prevent conflicting guidance).

Repo/worktrees:

- Main worktree: `agent-harbor` (current branch may be `workspacebench-mac-rebased`)
- Research worktree: `../agent-harbor-research-agentic-ux-competitors` on branch `research-agentic-ux-competitors`

First steps:

1. In `../agent-harbor-research-agentic-ux-competitors`:
   - `git status`
   - `git add research/`
   - commit + push to `research-agentic-ux-competitors`
2. Continue research notes:
   - For each source: create
     - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`
     - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.short.md` (≤10 lines)
   - Use “source-first, then AH mapping”, with “reusable vs competing” calls.
3. Start/continue synthesis:
   - Extract the 5–10 most durable ideas across the whole folder into a rolling “frontier harness ideas” synthesis doc, with practical examples.

Research harness improvements (main worktree):

1. There is a new linter:
   - `scripts/lint-agent-instructions.py`
   - `just lint-agent-instructions`
     It currently detects:
   - multiple instruction files in the same directory that differ,
   - conflicting `.status.org` vs `.status.md` guidance (fixed in root `AGENTS.md`).
2. Decide how to land these changes:
   - commit them on the appropriate branch, or cherry-pick into the research branch.
3. Next improvements to implement (pick 1–2):
   - Extend linter with a few additional machine-detectable directives (keep conservative).
   - Prototype “synthesized effective ruleset”: compile all applicable instruction files into a single generated ruleset artifact (with provenance + conflict report) and use it as the sole agent input.

Constraints:

- Don’t modify tests to “make them pass”.
- Keep changes minimal and focused.
- Prefer tooling that is deterministic and low-false-positive.

Deliverables for this session:

- A commit on `research-agentic-ux-competitors` containing the moved research notes (and any new notes you add).
- Either a commit (or a clear plan) landing the instruction linter improvements.
