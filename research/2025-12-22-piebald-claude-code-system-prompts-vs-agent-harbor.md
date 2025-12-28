# Piebald “Claude Code System Prompts” repo — Implications for Agent Harbor

Source: https://github.com/Piebald-AI/claude-code-system-prompts  
Related: `tools/updatePrompts.js` (token counting + README update), `CHANGELOG.md` (prompt drift across versions)

This note summarizes what this repo is and what it reveals about Claude Code’s “prompted harness” architecture (post-first), then maps it to Agent Harbor’s product direction (safe long-horizon autonomy, time-travel/rollback, and verification-first engineering).

## Agent Harbor context (relevant anchors)

- **Harness + substrate**: prompts/tools/UX shape behavior, but substrate (sandbox + time-travel + reproducibility) is where long runs become safe.
- **Artifacts as product**: stable, inspectable outputs (diffs/logs/traces/notes) are how long-horizon work stays debuggable.
- **Long-loop reliability**: anti-halting + recovery + explicit state prevent “agent stops halfway” from being a hard failure.

## What this repo is (post-first)

This repository is a curated, versioned **decomposition of Claude Code’s system prompt** into many discrete markdown files:

- **Main system prompt** (“core behavior/tone/tool policy”).
- **Subagent prompts** (e.g., Explore, Plan mode).
- **Utility prompts** (conversation summarization, session notes, prompt suggestions, etc.).
- **Builtin tool descriptions** (Bash, Task, TodoWrite, ReadFile, etc.).
- **System reminders** (e.g., plan mode reminders).

Each file includes metadata (name/description/Claude Code version and interpolated variables), and the README lists **token counts** per prompt component for a given Claude Code release (currently v2.0.75 in the README).

The repo’s key thesis is explicit: **Claude Code doesn’t have “one system prompt”**; it’s “40+ strings” living inside a minified JS bundle, conditionally assembled based on environment/config, plus large tool descriptions and specialized subagents.

## How it’s maintained (and why that matters)

The included updater script (`tools/updatePrompts.js`) shows the operational practice:

- Prompts are sourced from a structured JSON (likely extracted from Claude Code tooling).
- Prompt content is reconstructed from `pieces` + variable identifiers into a single markdown file.
- Token counts are computed (they use Anthropic’s `messages/count_tokens` endpoint) and only re-counted for changed/new prompts.
- The README is regenerated from prompt metadata and token counts.
- The changelog tracks prompt drift across many Claude Code versions.

This is effectively “**prompt-as-code**” hygiene:

- modular components,
- versioning,
- diffability,
- and measurable footprint (token budgets).

## What it reveals about Claude Code’s harness design (notable patterns)

### 1) Read-only subagents for exploration/planning

The Explore and Plan prompts (as captured here) are explicitly **read-only** and prohibit file modification and even writing temp files (including `/tmp`). They strongly constrain Bash to read-only commands (ls/git status/log/diff/find/cat/head/tail).

This is a “safety by role” pattern: exploration and planning are separated from editing/execution, reducing the blast radius of mistakes.

### 2) “Task”/subagent spawning as a context-management tool

The main system prompt and tool descriptions treat spawning subagents as a **token economy and focus tool**:

- use a file-search specialist rather than running many searches in the main context,
- run agents in parallel when independent,
- and (in some versions) support resume/background operation.

This matches the lived reality that long tasks fail in sharp/jagged ways unless the harness manages context pressure.

### 3) Session notes are a first-class continuity artifact

The repo includes:

- a **session notes template** with a “Current State” section (plus task spec, files/functions, workflow, errors, learnings, etc.).
- **update instructions** that aggressively enforce template stability and require “Current State” to be updated for continuity after compaction.

This is a concrete example of “durable memory as an artifact”, not an implicit conversation.

### 4) Sandbox discipline and trust boundaries

The Bash sandbox note emphasizes:

- sandboxed-by-default commands,
- “disable sandbox” only when explicitly requested or clearly required by sandbox-caused failure,
- and avoiding allowlisting sensitive paths.

Even though this is tool/prompt-level rather than OS enforcement, it’s a strong signal that frontier-harness designers treat “permission bypass drift” as a real failure mode.

### 5) Prompt drift is measurable and meaningful

The changelog records granular changes (new/removed prompts, new tool fields, revised safety language, etc.). This implies:

- small prompt tweaks are operationally important,
- prompt drift should be tracked like code because it changes behavior.

## Mapping to Agent Harbor: alignment, gaps, opportunities

### Alignment

- AH already treats rules/specs as central and emphasizes verification and minimal diffs.
- Claude Code’s prompt components reinforce several durable harness lessons:
  - role separation (plan/explore vs edit),
  - explicit continuity artifacts (“Current State”),
  - and guardrails around sandbox/permissions.

### Gaps / differentiation

- This repo is about **prompted harness behavior** (policy + role prompts + tool descriptions), not the execution substrate.
- AH’s differentiator can be the substrate layer:
  - stronger isolation guarantees (sandbox profiles),
  - rollback/time-travel semantics,
  - reproducibility and multi-OS verification,
  - and stable run artifacts that can be replayed/inspected.

### Opportunities for AH

- **Prompt/rules hygiene**: treat our own prompt packs and tool descriptions as modular, versioned artifacts with token budgets and changelogs (tie to eval results).
- **Role-level safety**: formalize “read-only” exploration/planning agents (and enforce at the sandbox/tooling layer).
- **Continuity artifact**: adopt a stricter “Current State must be updated” rule for long-horizon tasks (ledger + status) and attach it to time-travel snapshots.
- **Permission drift prevention**: design the UI/UX so “disable sandbox” is visibly exceptional and audited, not a path of least resistance.

## Competitive read

Piebald is building an “agentic AI developer experience” and this repo supports that ecosystem (introspection + patching via `tweakcc`). It’s adjacent to Agent Harbor:

- overlaps in harness strategy (prompt modularity, subagents, continuity, safety),
- but does not address (publicly) the deeper substrate-level guarantees AH is aiming to productize (secure YOLO mode + time-travel + multi-OS reproducibility).

## Practical takeaways for Agent Harbor

- Treat prompts/tool descriptions/rules as code: modularize, version, diff, and track token budgets.
- Separate “explore/plan” (read-only) from “edit/execute” (state-changing) by default, and enforce at the substrate boundary.
- Make continuity artifacts explicit (Current State + key decisions) and keep them synchronized with time-travel snapshots.
- Make sandbox bypass rare, explainable, and auditable; prevent “permission bypass drift”.

