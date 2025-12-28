# Stevey Yegge “Beads” (bd) — Implications for Agent Harbor

Source: https://github.com/steveyegge/beads

This note summarizes Beads (post-first), then maps it to Agent Harbor’s product direction (safe long-horizon autonomy, time-travel, and durable memory artifacts).

## Agent Harbor context (relevant anchors)

- **Secure YOLO for hours**: run long agent loops safely via isolation + anti-halting + auditability.
- **Time-travel + forking**: rewind and branch from precise filesystem states to recover from jagged failures.
- **Specs/tests as the operational truth**: “done” is defined by verifiers, not narrative summaries.
- **Durable memory artifacts**: `.status.md` milestones + research notes + continuity-ledger guidance to survive compaction and handoffs.

## What Beads is shipping (post-first summary)

### 1) A “task memory” layer: replace markdown TODOs with a dependency graph

Beads positions itself as a persistent, structured memory for coding agents:

- Issues have IDs, title/description, status/priority/type, plus audit events.
- Dependencies have semantics (`blocks`, `parent-child`, `related`, `discovered-from`).
- `bd ready` is the key primitive: it computes “unblocked work” so an agent can pick the next task without re-reading a long plan doc.

### 2) “Git as database”: JSONL ledger + local SQLite cache

Beads’ architecture is explicitly built around distributed, branch/merge-friendly collaboration:

- **Canonical ledger**: `.beads/issues.jsonl` (git-tracked), one JSON line per entity (issue, dependency, label, comment).
- **Fast local state**: `.beads/beads.db` (SQLite, gitignored) for queries/joins/search and dependency traversal.
- **Sync model**: CRUD writes land in SQLite; background export/import keeps JSONL and DB convergent; git moves JSONL between clones.
- **Merge strategy**: hash-based IDs prevent “two agents created bd-10” collisions; optional merge driver does semantic merging for the JSONL file.

This is explicitly optimized for “multiple agents / multiple branches” without needing a central coordination server.

### 3) Agent-first ergonomics: JSON output + context injection hooks

Beads leans hard into “make it easy for agents to use the tool correctly”:

- Most commands support `--json` for machine-readable output.
- There is an explicit “context injection” mechanism: `bd prime` is intended to inject a compact (~1–2k token) workflow reference into an agent session.
- Integration design prefers **CLI + hooks** over MCP because MCP tool schemas can add large token overhead; MCP exists as a fallback when a shell is unavailable.

### 4) Memory decay and retrieval: compaction + restore

Beads has a “graceful decay” story:

- `bd compact` supports analyzing candidates and applying an agent-provided summary (so old closed issues stop consuming attention/context).
- “Restore” is conceptualized as: original detail is discarded from the live issue, but remains viewable in git history via `bd restore <id>`.

This is a concrete “bounded memory” approach: keep outcomes, decay details, retain recoverability.

### 5) Workflows for “don’t pollute PRs”: planning repo or metadata branch

Two strong workflow patterns are baked into the docs:

- **Contributor planning repo** (multi-repo routing/hydration): route “planning” issues into a separate repo (e.g., `~/.beads-planning`) so upstream PRs stay clean.
- **Protected main branch support**: commit issue updates to a dedicated sync branch (e.g., `beads-metadata`) using an internal git worktree, keeping the code branch untouched.

### 6) Sandboxed environments: a deliberate degraded mode

Beads has explicit handling for tool sandboxes (Codex/containers/etc.):

- `--sandbox` mode disables daemon + auto import/export to avoid “can’t signal the daemon → DB stays stale” loops.
- The intended fallback is manual `bd sync` when you’re back in a non-restricted environment.

### 7) “Wisps and molecules”: ephemeral step-tracking that squashes into a digest

Beads distinguishes between:

- durable issues that sync via JSONL, and
- “wisps” spawned from a “molecule” template that exist only locally during execution,

…and can be squashed into a permanent digest issue so the shared ledger stays compact and outcome-focused.

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### 1) Beads is a strong “memory substrate” complement to AH’s execution substrate

Agent Harbor is primarily an execution + orchestration layer (sandboxes, time-travel, multi-OS verification). Beads is primarily a task/memory layer (structured backlog + deps + audit trail) that persists across sessions.

**Fit:** Beads can sit “above” AH workspaces as the canonical task DAG, while AH handles safe long-running execution and recovery.

### 2) Don’t replace specs: Beads tracks work, not correctness

Beads can store acceptance criteria inside issue descriptions and link to:

- spec docs (`specs/...`),
- verifier commands (`just test`, `cargo test`, etc.),
- known pitfalls and environment constraints.

But it should not replace:

- **specs/tests** as the normative definition of behavior, or
- harness-level verification gates.

### 3) It can partially replace plans/status — but only for certain layers

Recommended split (if we adopt Beads-like ideas):

- **Session plan (minutes–hours):** keep using a small in-chat plan (`update_plan`) or a short checklist; it’s optimized for immediate execution.
- **Project backlog & dependency graph (days–weeks):** Beads excels here and can replace “messy markdown TODO plans”.
- **Milestone `.status.md` files:** Beads can mirror these as epics/tasks, but `.status.md` remains valuable for rich narrative, explicit verification checklists, and “definition of done” documentation.

In other words: Beads can replace a *plan document* as a backlog tracker, but not the *spec surface* or the *verification record*.

### 4) It complements (not replaces) the continuity ledger concept

Beads’ `bd prime` idea is compatible with Agent Harbor’s continuity-ledger guidance:

- Use a small “prime/briefing” artifact to re-ground quickly and keep token overhead low.
- Keep one canonical “what/why/now/next” continuity file for narrative decisions and open questions.
- Use Beads for structured state (tasks, deps, status), and the ledger for the “human story” of decisions and constraints.

### 5) Time-travel synergy: git-backed ledgers are naturally rewindable

Because Beads stores its source of truth in git, it naturally aligns with AH:

- AH snapshots can capture `.beads/issues.jsonl` and treat it as a first-class artifact.
- Beads’ `restore` (git history lookup) parallels AH’s time-travel (filesystem state rewind) as two complementary “recover the missing detail” mechanisms.

### 6) Multi-agent coordination: complementary strengths

Beads is explicit that “true multi-agent coordination” would need stronger locks/coordination; it focuses on the simpler case: many actors working on different tasks and syncing via git.

That maps well to AH’s strengths:

- AH prevents cross-session interference (process isolation, port conflicts, etc.).
- Beads prevents “task memory drift” and supports a shared backlog with minimal merge pain.

## Competitive read (is this competing with Agent Harbor?)

- Beads is not an execution harness; it’s a “git-native task memory layer” optimized for agent workflows.
- It competes with *parts* of AH’s memory story (plans/backlogs), but complements AH’s core moat: sandboxing, time-travel, multi-OS verification, orchestration, and observability.
- Strategically, it’s a strong signal that “memory artifacts should be structured, mergeable, and agent-optimized” rather than ad-hoc markdown.

## Practical takeaways to test in Agent Harbor

- Treat a **dependency-aware task DAG** (git-backed, mergeable) as a first-class memory artifact; keep specs/tests separate and link to them from tasks.
- Add an explicit **“prime”/briefing generation** step (and pre-compaction refresh) that injects only the minimum needed context.
- Provide a “no PR pollution” option: commit memory artifacts to a dedicated branch/repo (Beads’ sync-branch and planning-repo patterns).
- Prefer “bounded memory with recoverability”: decay/compact old details but keep a restore path (git history and/or time-travel snapshots).
- Design for sandbox constraints: either control daemons/processes robustly, or offer a deliberate degraded mode that still preserves correctness.

