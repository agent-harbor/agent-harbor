# Agentic Coding: Memory + Harness Notes (Anthropic “long-running agents” pattern)

Last updated: 2025-12-14

## Sources (primary)

- Tweet thread seed (Hesam): <https://x.com/Hesamation/status/1999255592242737658>
- Anthropic engineering writeup: <https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents>
- Claude Agent SDK overview (linked by Anthropic): <https://platform.claude.com/docs/en/agent-sdk/overview>
- Anthropic quickstart code (linked by Anthropic): <https://github.com/anthropics/claude-quickstarts/tree/main/autonomous-coding>
- Video referenced in the tweet’s screenshot (Nate B Jones): <https://www.youtube.com/watch?v=xNcEgqzlPqs>
- Nate’s Substack post linked in the video description (paywalled preview): <https://natesnewsletter.substack.com/p/executive-briefing-the-memory-gap>

## Sources (secondary / convenience)

- Recapio “digest” page for the YouTube video (third-party summary; verify against primaries): <https://recapio.com/digest/al-agents-that-actually-work-the-pattern-anthropic-just-revealed-by-ai-news-strategy-daily-nate-b-jo>

## Core idea (what “actually makes agents work”)

The common failure mode in long-horizon agentic coding isn’t “model intelligence,” it’s _state continuity_:

- Agents operate in discrete context windows; new sessions are effectively “new workers on a shift” with no memory.
- Without a durable, structured representation of (1) capabilities, (2) goals/requirements, and (3) prior failures/attempts, agents either:
  - try to one-shot too much and leave half-implemented work, or
  - see partial progress and incorrectly declare the project “done”.

The fix is _domain/workflow memory_: persistent artifacts that encode “definition of done” and “current state” in a form the agent can reliably load and update each session.

## Anthropic’s concrete pattern: initializer + coding agent

Anthropic describes a two-prompt harness (same tools/system prompt; different initial user prompt):

### 1) Initializer agent (first run)

Creates durable artifacts so future sessions can re-ground quickly:

- `init.sh`: how to start the dev server and run baseline checks.
- `claude-progress.txt`: append-only progress log per session.
- A “feature list” file (they recommend JSON) expanding the user prompt into many explicit, end-to-end requirements, each with steps and `passes: false` initially.
- An initial git commit so “git history” becomes part of the agent’s memory substrate.

Anthropic reports JSON works better than Markdown for this because models are less likely to accidentally overwrite/reshape it.

Example feature list item (from Anthropic):

```json
{
  "category": "functional",
  "description": "New chat button creates a fresh conversation",
  "steps": [
    "Navigate to main interface",
    "Click the 'New Chat' button",
    "Verify a new conversation is created",
    "Check that chat area shows welcome state",
    "Verify conversation appears in sidebar"
  ],
  "passes": false
}
```

### 2) Coding agent (every subsequent run)

Follows a standard “boot ritual,” then makes _one incremental change_:

- Re-ground from artifacts:
  - `pwd`
  - read `claude-progress.txt`
  - read the feature list JSON and pick one failing/high-priority item
  - inspect `git log` to understand recent changes
- Run a baseline E2E smoke test (so you don’t build new work on a broken base).
- Implement exactly one feature/fix, then verify it end-to-end.
  - For web apps, Anthropic highlights that browser automation tools materially improve correctness vs. unit tests / `curl` alone.
- Update memory artifacts:
  - flip only the chosen item’s `passes` field to `true` (don’t rewrite the backlog)
  - append to `claude-progress.txt`
  - commit to git with a descriptive message

The “leave the campsite cleaner than you found it” rule is explicit: end each session in a mergeable, documented state.

## Implications for “agentic coding” design

- Treat “memory” as a _first-class product surface_: if you don’t design the artifacts + rituals, you get thrashing.
- Turn vague prompts into an explicit, machine-readable backlog with pass/fail acceptance steps.
- Force atomic progress: pick one item → implement → test → record → commit.
- Don’t rely on compaction alone; compaction can lose critical constraints and doesn’t prevent “premature victory.”
