# Anthropic “Domain Memory” Pattern for Agentic Coding — Notes

**Fetch date:** 2025-12-15

## Sources inspected

- Tweet: <https://x.com/Hesamation/status/1999255592242737658>
- Video recap (summary + transcript pointer): <https://recapio.com/digest/al-agents-that-actually-work-the-pattern-anthropic-just-revealed-by-ai-news-strategy-daily-nate-b-jo>
- YouTube video (as referenced by recap/search): `DCC8h3X0vME` (video appears unavailable as of 2025-12-27)
- Anthropic Engineering: “Building agents with the Claude Agent SDK” <https://www.anthropic.com/engineering/building-agents-with-the-claude-agent-sdk>
- Anthropic Engineering: “Building Effective AI Agents” <https://www.anthropic.com/engineering/building-effective-agents>
- Claude Agent SDK (Python): <https://github.com/anthropics/claude-agent-sdk-python>
- Claude Agent SDK (TypeScript): <https://github.com/anthropics/claude-agent-sdk-typescript>
- Claude Agent SDK docs: <https://platform.claude.com/docs/en/agent-sdk/overview>

## Core idea (tweet + recap)

- The biggest determinant of “agents that actually work” is not the model/framework/MCPs, but **memory/context**: what the agent can do, what “done” means, and what already happened (failures + partial progress).
- “Domain memory” / “workflow memory” = persistent, structured state for a specific workflow (not just ephemeral chat history, and not just vector search/RAG).

## The pattern (as described in the recap)

**Two-agent workflow**

1. **Initializer agent**
   - Expands the user request into a durable, machine-readable “definition of done”.
   - Creates artifacts like:
     - a feature/backlog list with explicit pass/fail criteria
     - a progress log (what was tried, what failed, what to do next)
2. **Coding agent**
   - On every run: reorients by reading domain memory + repo state.
   - Makes one incremental change, runs verification, updates memory, and (often) commits to Git.
   - Dies without “needing” long-lived internal memory because the _workflow_ retains state.

**Why it helps**

- Avoids “amnesiac agents” that re-derive the goal every time.
- Makes progress **atomic + observable** (each step is verifiable).
- Creates a consistent boot ritual that keeps the agent oriented.

## Agent harness framing (Anthropic Engineering post)

- Claude Code / Agent SDK loop: **gather context → take action → verify → repeat**.
- “Context engineering” via the filesystem: keeping structured artifacts on disk that the agent can search/refresh (vs stuffing everything into prompt text).
- Tooling primitives emphasized:
  - file search (agentic search) + selective reading of large files (e.g., `grep`, `tail`)
  - subagents for parallel work + context isolation
  - compaction/summarization for long runs

## Concrete actionable takeaways (for agentic coding systems)

- **Externalize goals** into a checklist/backlog with explicit verification steps.
- **Persist state** across runs: progress logs, failure notes, status files, invariant constraints, “gotchas”.
- **Standardize the boot sequence**: read memory → run quick checks → pick one item → implement → test → update memory.
- **Keep progress small**: one failing requirement at a time; avoid “big bang” changes.
- **Prefer verifier-equivalent checks** to reduce false confidence.

## Why this matters for Agent Harbor

This pattern strongly matches the repo’s own direction:

- “Tests are the spec” + compile/test/fix loops.
- Progress/status files as the durable “domain memory” layer.
- “Time travel” + snapshots as an operational complement to domain memory (recoverable state + replay).
