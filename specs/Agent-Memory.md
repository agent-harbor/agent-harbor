---
title: Agent Memory
status: Draft
last_updated: 2026-03-17
---

# Agent Memory

## Summary

Agent Memory is the persistence layer for experiential knowledge accumulated by agents. Memory is stored as **markdown files** in the workspace's `.ah/memory/` directory. Agents create and edit these files directly using standard file operations. The Semantic Index indexes memory files alongside specs and documentation, enabling semantic recall without a separate database.

## Goals

- Persist knowledge as human-readable, editable markdown files.
- Enable semantic recall via the Semantic Index (no separate memory DB).
- Keep memory scoped to the workspace.
- Let agents manage their own memory through prompt engineering (no special CLI commands).

## Non-Goals

- Providing a structured database for memory (that is what the Semantic Index is for).
- Exposing memory management CLI commands (agents edit files directly).
- Automatic decay/consolidation algorithms (agents tidy their own memory as part of regular task execution).

## Relationship to the workspace knowledge base

Proposed 2026-11-24. The
[workspace knowledge base](Fleet-Balance/Operator-Remedies.md#the-workspace-knowledge-base)
(`.ah/knowledge/`) holds workspace knowledge the operator has confirmed, in
pages the manager maintains and links from its behavior files. Memory holds
what agents noted for themselves. A memory note becomes knowledge only when
an operator interview confirms it; dreaming sessions may read memory as
evidence.

## Relationship to the Manager Journal

The [Manager Journal](Manager-Agent.md#memory-layers) is the Manager's own near-term memory: it is in every Manager session's seed and the Manager writes it as it works. Agent Memory is not in the seed. Worker sessions and the Manager read it on demand, and the Manager Journal's entries point into it where a note matters to a decision.

## Memory Directory Structure

```
.ah/memory/
├── preferences.md          # user preferences and working patterns
├── expertise.md            # the user's expertise per domain (the user profile)
├── decisions.md            # architectural and design decisions made
├── procedures.md           # how-to knowledge for this workspace
├── project-context.md      # facts about the project and codebase
└── episodes/
    ├── 2026-03-15-auth-refactor.md    # what happened during specific tasks
    └── 2026-03-17-search-integration.md
```

All files live under the workspace root. The `episodes/` subdirectory holds per-task or per-session narrative records. The top-level files hold long-lived factual knowledge.

In a hosted deployment the workspace is on the organization's executor. A session of the task placed on another executor than the task's works on a copy of the task's `.ah/` (memory included) that the server copies in when it starts and merges back when it ends: separate edits to a memory file are merged line by line, and two different changes to the same lines keep the task's version in place with the session's beside it (`<name>.sync-conflict-<session>.md`), so no edit is lost ([Hosted-Tenant-Isolation.md §Task state on more than one executor](Hosted-Tenant-Isolation.md#task-state-on-more-than-one-executor)).

## Memory File Format

Each file is plain markdown with optional YAML frontmatter for metadata:

```markdown
---
type: preference
last_updated: 2026-03-17
---

# User Preferences

- Prefers concise commit messages (one line, imperative mood)
- Wants Slack notifications for task completions, email for failures
- Works 09:00-18:00 CET; avoid notifications outside those hours
- Prefers TypeScript over JavaScript for new code
```

Agents append, edit, and reorganize content within these files using the same file operations they use for any other markdown file. There is no required schema beyond the frontmatter fields shown above.

## Memory Types

Memory types correspond to file categories, not database types.

### Preferences (`preferences.md`)

User preferences, communication style, and working patterns.

**Examples:**

- "Prefers concise commit messages (one line, imperative mood)."
- "Wants Slack notifications for task completions, email for failures."
- "Prefers TypeScript over JavaScript for new code."
- "Works 09:00-18:00 CET; avoid heartbeat notifications outside those hours."

**Lifecycle:** Long-lived. Updated explicitly by user instruction or inferred from behavior patterns.

### Expertise (`expertise.md`)

The user's profile of strengths and weaknesses, per domain (operator,
2026-11-19: "Agent Harbor is supposed to have a profile for user (or to build
one over time), trying to understand the strengths and weaknesses in the
knowledge of the user"). One line per domain the agents have evidence about:

```markdown
- security: expert. Corrected the token-scope design twice (journal 2026-11-12, 2026-11-15).
- ux: familiar. Chooses between layouts quickly; asked for explanations of a11y terms.
- nix: novice. Asked what a flake input is (episode 2026-11-03-onboarding).
```

- **Levels**: `expert`, `familiar`, `novice`. A domain with no line has no
  evidence. When an agent needs the user's level in such a domain (the
  `judgement` approval policy does), it asks the user once, and writes the
  answer as the domain's line, citing the question (operator decision,
  2026-11-24).
- **Built over time** from the user's answers and corrections: a correction of
  an agent's technical choice is evidence of expertise; a question about a
  domain's basics, or an answer delegating the choice ("you decide"), is
  evidence of less. Each line cites its evidence, and the latest evidence wins
  over older. The person's free-form `about` in the
  [organizational context](Organizational-Context.md) seeds it.
- **The user can read and edit it** like any memory file; an edit by the user
  is final until the user changes it.
- **Who reads it**: the `judgement` approval policy of the requirements ledger
  ([Manager-Agent.md → FM-REQ50](Manager-Agent.md#fm-req50-the-approval-policy-decides-which-requirements-land-approved)),
  which approves more and asks less in the domains where the user is less
  expert; and any agent deciding how much to explain.

**Lifecycle:** Long-lived. Updated when the evidence changes.

### Decisions (`decisions.md`)

Architectural choices, design rationale, and constraints.

**Examples:**

- "The project uses SQLite, not Postgres, for persistence."
- "Memory is stored as markdown files rather than a SQLite database."
- "We chose hybrid BM25 + vector search over pure vector search."

**Lifecycle:** Long-lived. Updated when decisions change or are superseded.

### Procedures (`procedures.md`)

How-to knowledge for this workspace.

**Examples:**

- "To run the full test suite: `nix develop -c cargo test --workspace`"
- "When modifying the TUI, always run snapshot tests: `cargo test -p ah-tui -- --update-snapshots`"
- "Spec files go in `specs/` with frontmatter: title, status, last_updated."

**Lifecycle:** Long-lived. Updated when procedures change. Frequently recalled during task execution.

### Project Context (`project-context.md`)

Facts about the project, key technologies, team structure, and codebase layout.

**Examples:**

- "The REST API is defined in `crates/ah-server/src/api/`."
- "CI runs on GitHub Actions with Nix-based builds."
- "The workspace contains 14 Rust crates and a TypeScript loop driver."

**Lifecycle:** Long-lived. Updated as facts change.

### Episodes (`episodes/*.md`)

Narrative records of what happened during specific tasks or sessions. Each episode file is named with a date prefix and a short descriptor.

**Examples:**

- "On 2026-03-10, we refactored the session model. The key challenge was backward-compatible schema changes."
- "Task #42 failed three times because the test relied on network access in the sandbox."
- "User asked us to revert the authentication change on 2026-03-15."

**Lifecycle:** Created per-task or per-session. Over time, agents consolidate old episodes into the factual files (decisions.md, project-context.md, procedures.md) and remove the originals.

## How Agents Use Memory

### Reading Memory

Agents read memory files when a task calls for them: the `judgement` approval policy reads `expertise.md`, and an agent deciding how much to explain reads `preferences.md`. The Semantic Index indexes all `.ah/memory/` files as `doc_type: "memory"`, so agents can also query memory semantically:

```bash
ah search --memory "authentication decisions"
```

This returns results from memory files only, ranked by semantic relevance. Without the `--memory` flag, `ah search` returns results from both specs/documentation and memory files together.

### Writing Memory

At the end of a session, an agent writes relevant observations to the appropriate memory files. This is driven by prompt engineering: the agent's system prompt includes instructions to externalize important knowledge before the session ends. The Manager records what it decided and saw in the Manager Journal and writes durable statements of the operator to the document that owns them ([FM-REQ28](Manager-Agent.md#fm-req28-evaluating-every-operator-message-for-requirements-manager-behavior-or-host-memory-fork-to-distill)); it writes to memory only a note that fits no such document.

Typical write triggers:

- After making a decision: record the rationale in `decisions.md`.
- After completing a task: create an episode in `episodes/`.
- After learning a user preference: record in `preferences.md`.
- After discovering a build/test procedure: record in `procedures.md`.

### Consolidation

Periodically (during regular task execution), the agent that finds the `episodes/` directory large reviews it and consolidates old entries into the factual files. This is not a scheduled job; it happens naturally as part of the agent's heartbeat or task work when the episodes directory grows large.

The consolidation process:

1. Read old episode files in `episodes/`.
2. Extract durable facts, decisions, and procedures from the narrative.
3. Append or update the relevant top-level memory files.
4. Delete the consolidated episode files.

Agents determine what counts as "old" based on their own judgment. The prompt engineering encourages consolidation when the episodes directory contains more than ~10 files or files older than two weeks.

## Semantic Index Integration

Memory files are indexed by the Semantic Index as documents with `doc_type: "memory"`. This means:

- `ah search "auth system decisions"` returns results from both specs AND memory files.
- `ah search --memory "preferred test framework"` limits search to memory files only.
- An agent that needs older notes queries memory via the same search infrastructure used for specs and documentation; [derived recall](Manager-Agent.md#-derived-recall-planned) may serve the Manager the same pointers at spawn.

The Semantic Index watches the `.ah/memory/` directory for changes and re-indexes files automatically. Memory files are chunked and embedded the same way as any other markdown document.

### Context Assembly

The prompt of a task's startup session holds the `.md` files that lie directly in `.ah/memory/`: regular files of at most 1 MiB that no link leads to, together at most 50 MiB. Any other is left out; the server's log names one that cannot be read, one over 1 MiB, and the one at which the 50 MiB are reached.

When the system assembles context for a worker session that has no seed of its own, it:

1. Loads `preferences.md` in full (always included).
2. Queries the Semantic Index with the task prompt, filtered to `doc_type: "memory"`.
3. Includes the top-ranked memory chunks within the token budget.
4. Formats the recalled memories as a structured block in the system prompt.

```markdown
## Recalled Memories

### Preferences

- Prefers concise responses with code examples.
- Commit messages: one line, imperative mood, no period.

### Relevant Context

- The auth system was refactored on 2026-03-10. Key files: `crates/ah-auth/`.
- OAuth integration requires sandbox network exceptions.

### Procedures

- To test auth changes: `cargo test -p ah-auth --features=integration`.
```

## Comparison with OpenClaw

OpenClaw stores memory as markdown files (`MEMORY.md`, `memory/*.md`) with keyword search and optional vector indexing (QMD). Agent Harbor's approach is similar in using markdown files but differs in several ways:

| Aspect        | OpenClaw                       | Agent Harbor                                     |
| ------------- | ------------------------------ | ------------------------------------------------ |
| Storage       | `MEMORY.md` + `memory/*.md`    | `.ah/memory/` with categorized files             |
| Search        | Keyword + optional QMD vectors | Hybrid BM25 + vector via Semantic Index          |
| Scoping       | Per-agent (global)             | Per-workspace                                    |
| Structure     | Single file or flat directory  | Categorized files (preferences, decisions, etc.) |
| Consolidation | Compaction hooks               | Agent-driven via prompt engineering              |
| Editing       | Agent edits files directly     | Agent edits files directly                       |

Both approaches share the principle that memory should be human-readable and editable. The key difference is search quality: Agent Harbor's Semantic Index provides hybrid retrieval (BM25 + vector) over memory content, while OpenClaw relies on keyword matching or a separate QMD tool.

## Configuration

```toml
[memory]
directory = ".ah/memory"    # relative to workspace root
index_with_semantic = true  # index memory files in the Semantic Index
```

No CLI commands exist for memory management. Memory is managed by agents editing files directly. The only CLI interaction is `ah search --memory`, which queries the Semantic Index filtered to memory documents.

## Crate Architecture

Agent Memory has no dedicated crate. Memory files are plain markdown, and agents use standard file operations to read and write them. The Semantic Index (via `ah-doc-index`) indexes memory files alongside specs and documentation. The agents' prompt engineering (in the TypeScript loop driver for the Manager's loop) handles when and how to write and read memory.

The relevant code lives in:

- **`ah-doc-index`** — indexes `.ah/memory/` files as `doc_type: "memory"`, watches the directory for changes, and serves search queries.
- **TypeScript loop driver** — contains the Manager Agent's system prompt, which includes instructions for memory writes at session end and consolidation during task execution.

## Cross-References

- [Semantic Index](Semantic-Index.md) — indexes memory files for semantic recall
- [Manager Agent → Memory Layers](Manager-Agent.md#memory-layers) — where memory sits among the Manager's layers; the Manager Journal is its near-term memory
- [Workspaces](Workspaces.md) — memory files live in the workspace's `.ah/memory/`
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — episodic memories from task execution
