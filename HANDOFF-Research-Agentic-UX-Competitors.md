# Handoff — Research Work + Research Harness (Agent Harbor)

<!-- cspell:ignore workspacebench ericw Tembo Goedecke -->

## Where the research work lives now

Research notes were moved out of this worktree (`agent-harbor`, branch `workspacebench-mac-rebased`) into the dedicated research worktree:

- Path: `../agent-harbor-research-agentic-ux-competitors`
- Branch: `research-agentic-ux-competitors`
- Remote branch: `origin/research-agentic-ux-competitors`

In that worktree, the moved files are currently **untracked** (ready to `git add` + commit).

## Research note conventions (current)

- One long note per source:
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`
- One short note per source (≤10 lines):
  - `research/YYYY-MM-DD-<slug>-vs-agent-harbor.short.md`
- Style: “source-first, then Agent Harbor mapping”, with concrete product/harness implications.

## What was added (and moved) in the latest batch

These notes were created in this session and moved into the research worktree:

- Anthropic: Confidential Inference via Trusted VMs
  - `research/2025-12-29-anthropic-confidential-inference-trusted-vms-vs-agent-harbor.md`
  - `research/2025-12-29-anthropic-confidential-inference-trusted-vms-vs-agent-harbor.short.md`
- Eric Wang tweet (image): “GPT‑5 for Coding” prompting tips
  - `research/2025-12-29-ericw-ai-openai-gpt-5-for-coding-prompting-tips-vs-agent-harbor.md`
  - `research/2025-12-29-ericw-ai-openai-gpt-5-for-coding-prompting-tips-vs-agent-harbor.short.md`

Other existing notes in the moved batch include: Tembo docs, Sean Goedecke code review framing, Reddit agent workflows, a16z “Big Ideas 2026”, etc.

## Research work “next”

1. In `../agent-harbor-research-agentic-ux-competitors`:
   - `git status`
   - `git add research/`
   - commit + push to `research-agentic-ux-competitors`

2. Continue ingesting sources (tweets/blogs/videos) using the same pattern:
   - long note + short note
   - explicit “related to AH / not related / competing / reusable ideas” section

3. Start/continue an “essence extraction” pass:
   - For each long note, extract ≤10 lines of the most durable insights into a companion summary doc (or a rolling synthesis file), then translate those into actionable harness principles for AH.

## Research harness improvements (work in this worktree)

### What was done

We implemented a first “conflicting instructions” linter and fixed one real contradiction it found:

- **Conflict found**: root `AGENTS.md` implied new status files are `.status.md`, but `specs/AGENTS.md` + `specs/Public/Status-Files.md` require `.status.org`.
- **Fix**: updated `AGENTS.md` to make `.status.org` the canonical format and label `.status.md` as legacy.

New linter:

- Script: `scripts/lint-agent-instructions.py`
- Just target: `just lint-agent-instructions`
- Current behavior:
  - errors if multiple instruction files in the same directory differ (tool-dependent precedence risk),
  - errors on a small set of machine-checkable conflicting directives (currently: status file extension),
  - info if multiple instruction files exist but are identical (e.g., `AGENTS.md` + `CLAUDE.md` symlink/dup).

### Current state (important)

The harness changes are **not committed** in this worktree. `git status` here shows:

- modified: `AGENTS.md`, `Justfile`
- untracked: `scripts/lint-agent-instructions.py`

Decide whether to:

- commit these changes on the appropriate branch, OR
- cherry-pick them into the research branch/worktree if you want the tooling there immediately.

### Harness “next” ideas (high leverage)

1. **Expand the linter’s directive set**
   - Detect conflicts for a few more high-impact policies (examples):
     - “never modify tests” vs “ok to modify tests”
     - “run tests before finalizing” vs “don’t run tests”
     - “status files are `.status.org`” vs “`.status.md`”
   - Keep it conservative: only lint what can be detected reliably.

2. **Synthesized effective ruleset (compiled instructions)**
   - Generate a single “effective ruleset” artifact per task by combining:
     - repo root instruction file(s),
     - closest directory instruction file(s),
     - tool-specific instruction files (if present),
     - with explicit precedence + conflict reporting.
   - Feed that single compiled ruleset to the agent, so tool differences don’t change behavior.

3. **Integrate into CI / pre-commit (optional)**
   - Add the linter to pre-commit or CI once false positives are low.
