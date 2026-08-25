---
title: Feature Catalog
status: Draft
last_updated: 2026-04-24
---

# Feature Catalog

## Summary

A Feature Catalog is a navigable wiki of small org-mode files, one per feature, stored in `specs/Public/<Project>/features/`. The dependency graph is derived by parsing `depends_on` links across files. An auto-generated `Feature-Index.org` provides the full overview.

## Directory Structure

```
specs/Public/<Project>/features/
├── Feature-Index.org
├── user-authentication.org
├── document-editing.org
├── real-time-collaboration.org
└── ...
```

Each project's features live in their own `features/` directory under the project folder. File names use kebab-case and the `.org` extension.

## Feature File Format

Each feature is a small Emacs Org-mode file with the following structure:

- `#+TITLE:` -- Feature name (**max 50 characters** — must fit in a compact table row)
- `* Feature` section with a PROPERTIES drawer containing:
  - `:status:` -- `proposed` | `approved` | `in_progress` | `completed` | `deferred`
  - `:origin:` -- `developer` | `agent` — **provenance** of the feature. `developer`
    marks a feature the developer stated or mandated (part of the **authoritative requirements**,
    authoritative — agents must not drop or contradict it); `agent` marks a feature the agents
    discovered/inferred (e.g. table-stakes or infrastructure features), which is revisable.
    A `developer` feature is authoritative regardless of `:status:` (which tracks
    review/build state, a separate axis). See [Spec-Writing.md](Spec-Writing.md) §Provenance.
  - `:priority:` -- `P1` through `P10` (P1 = highest, P10 = lowest/de-prioritized)
  - `:complexity:` -- `trivial` | `low` | `medium` | `high` | `very_high`
  - `:depends_on:` -- space-separated feature file basenames (without `.org`)
  - `:milestone:` -- milestone ID this feature is assigned to (optional)
  - `:estimated_effort:` -- rough effort estimate (optional)
  - `:reported_by:` -- space-separated provider names that surfaced this feature
    during the discovery sweep (optional; written by `ah research`, absent on a
    hand-written file). A feature one provider of four found is a different
    finding from one all four found, and by the time a planner reads the file
    the sweep is over — so the attribution has to live in the file. See
    §"How a catalog is produced" below.
- A **short description** paragraph after the properties drawer (**max 280 characters** — one concise paragraph summarizing what the feature does and why)
- `* Acceptance Criteria` section with checklist items (**5-10 items**, each **max 120 characters**)
- `* Technical Description` section (optional) — free-form technical content with no length limit.
  This is where detailed architecture decisions, implementation approaches, trade-offs,
  and diagrams belong. Can contain code blocks, lists, and any org-mode formatting.
- `* Related Specs` section (optional) with links to detailed specs
- `* Notes` section (optional) for research findings (**max 500 characters**)

### Size Guidelines

Feature files are intentionally small — they are index entries, not full specifications. Detailed technical designs belong in separate spec documents linked from the `* Related Specs` section.

| Field                 | Max Length | Rationale                                       |
| --------------------- | ---------- | ----------------------------------------------- |
| Title (name)          | 50 chars   | Must fit in one table column without truncation |
| Description           | 280 chars  | One concise paragraph; fits in a detail panel   |
| Acceptance criterion  | 120 chars  | One line; must be objectively testable          |
| Criteria count        | 5-10 items | Enough to verify, not a full test plan          |
| Technical Description | No limit   | Full-screen detail view; architecture & design  |
| Notes                 | 500 chars  | Brief research context, not a research report   |

### Example Feature File

`real-time-collaboration.org`:

```org
#+TITLE: Real-Time Collaboration

* Feature
  :PROPERTIES:
  :status: proposed
  :priority: P2
  :complexity: very_high
  :depends_on: user-authentication document-editing websocket-infrastructure
  :milestone: M2
  :estimated_effort: 3-4 weeks
  :END:

Enable multiple users to edit the same document simultaneously with live cursor
tracking, conflict resolution, and presence indicators. The system uses
Conflict-free Replicated Data Types (conflict-free replicated data types) to ensure eventual consistency
without requiring a central authority for merge decisions.

* Acceptance Criteria

- [ ] Two users can open the same document and see each other's edits within 200ms
- [ ] Cursor positions and selections of remote collaborators are visible with user-colored indicators
- [ ] Offline edits merge correctly when the user reconnects without data loss
- [ ] Presence sidebar shows all active collaborators with their online/idle/offline status
- [ ] Undo/redo operates on the local user's changes only, not on remote edits
- [ ] Concurrent edits to the same paragraph produce a deterministic merged result
- [ ] System handles at least 10 simultaneous editors on a single document without degradation
- [ ] Edit history attributes each change to the correct user

* Technical Description

The collaboration engine is built on Conflict-free Replicated Data Types (CRDTs),
specifically using a Yjs-compatible protocol. Each document is represented as a shared
Y.Doc with the following sub-types:

- =Y.XmlFragment= for the document tree (maps to ProseMirror/TipTap nodes)
- =Y.Map= for per-user awareness state (cursor position, selection, user metadata)

** Architecture

#+BEGIN_SRC mermaid
graph LR
    A[Client A] <-->|WebSocket| WS[WS Server\nstateless]
    B[Client B] <-->|WebSocket| WS
    WS <-->|Redis PubSub| WS
    WS -->|persist| DB[(PostgreSQL\nY.Doc blobs)]
#+END_SRC

** Trade-offs

- *Yjs vs Automerge*: Yjs chosen for smaller wire format and better ProseMirror
  integration. Automerge has richer merge semantics but 2-3x larger sync messages
  for text-heavy documents.
- *Stateless WS servers*: Easier horizontal scaling but requires Redis PubSub for
  cross-server awareness broadcast. Adds ~5ms latency vs in-process routing.
- *Persistence strategy*: Full Y.Doc snapshots stored every 100 updates; incremental
  updates buffered in Redis. Snapshot compaction runs as a background job.

* Related Specs

- [[file:../../Collaboration-Engine.md][Collaboration Engine]] -- conflict-free replicated data type implementation details
- [[file:../../WebSocket-Protocol.md][WebSocket Protocol]] -- transport layer specification

* Notes

- Yjs and Automerge are the leading conflict-free replicated data type libraries; Yjs has better performance benchmarks
  for document editing workloads.
- Consider using awareness protocol from Yjs for cursor/presence sync.
- Mobile clients may need a simplified presence model to conserve bandwidth.
```

## Feature-Index.org Format

The `Feature-Index.org` file is auto-generated and lives at the root of the features directory. It lists all features with their status, priority, complexity, and dependency relationships. It is regenerated by `ah feature-catalog rebuild-index`.

The index contains:

1. A summary table of all features with columns for name, status, priority, complexity, and dependencies
2. A text representation of the dependency graph showing the topological ordering
3. Statistics (total features, features by status, features by priority)
4. A `* Discovery Sweep` section when the catalog came from `ah research`: how
   many providers were asked, which of them the catalog is built on, which were
   absent and why, and every cross-provider contradiction with the value carried
   and the rule that chose it. When there were none it says so — "checked and
   found none" must not read the same as "never checked".

Agents and tooling should never manually edit `Feature-Index.org`; it is always derived from the individual feature files.

## How a catalog is produced: `ah research`

A Feature Catalog is the output of the discovery phase, and `ah research` is the
command that produces it. Nothing in this format is meant to be typed by hand
first — the workflow is discover, then refine, then plan against it.

| Step        | Command                         | What it does to the catalog                                                           |
| ----------- | ------------------------------- | ------------------------------------------------------------------------------------- |
| Discover    | `ah research "<project idea>"`  | Writes one `.org` file per discovered feature, plus `Feature-Index.org`               |
| Expand      | `ah research --iterations N`    | Re-asks for what the previous pass missed; `consolidateSweep` keeps the earlier entry |
| Refine      | `ah research refine`            | Runs the completeness campaign over the catalog to its coverage gate                  |
| Consolidate | `ah research consolidate`       | Dedup / merge / split, and resolve contradictions across feature files                |
| Inspect     | `ah research status`            | Renders the coverage ledger — how far the completeness campaign has got               |
| Consume     | `ah spec --from-features <DIR>` | Feeds the catalog into specification generation                                       |
|             | `ah plan --from-features <DIR>` | Feeds it into milestone planning, gated on the completeness verdict                   |

Three properties of that pipeline matter to anyone reading a generated catalog:

- **A discovery pass is a SWEEP, and every provider's answer is in the
  catalog.** Discovery fans out to every configured provider and consolidates
  all of the answers: the union of the features found, deduped on the
  kebab-cased name, each one carrying `:reported_by:`. It does not take the
  first answer and discard the rest — the multi-modal sweep exists because each
  provider is blind to what the others surface, so a run that used one of four
  answers would be reporting breadth it does not have. Two consequences are
  visible in the output:
  - **Contradictions are recorded, not resolved silently.** When providers
    disagree about a feature's `:priority:`, `:complexity:`, `:origin:` or
    proposal marker, `Feature-Index.org` §"Discovery Sweep" names every position,
    the providers that held it, the value the catalog carries and the rule that
    chose it. Differing descriptions are kept side by side under the feature's
    `* Also described as` heading rather than collapsed. A contested `:origin:`
    resolves to `agent`: a disputed claim that the developer asked for something
    does not become binding on a majority vote.
  - **A provider that failed is named.** A three-of-four sweep is a success, and
    §"Discovery Sweep" says which one is missing and why. A catalog built on
    three opinions must not be indistinguishable from one built on four.
- **`:origin:` is set by the pipeline, not chosen by the writer.** Features the
  developer stated in the project description come back `developer`; everything
  the discovery pass inferred comes back `agent`. That is what makes the
  authoritative-requirements split (see `:origin:` above) mechanical rather than
  a matter of an agent's judgement about its own output.
- **`ah plan` will refuse a catalog that has not converged.** `enforcePlanGate`
  reads the discovery ledger for the directory named by `--from-features` and
  refuses to plan from one whose completeness campaign is still open. A catalog
  is a phase output, and planning against a half-discovered one is the failure
  the gate exists to prevent.

`Feature-Index.org` is regenerated on every discovery pass, so an operator never
runs an index command by hand in the normal flow.

## Dependency Rules

- No circular dependencies. Cycles are detected and reported as errors during validation.
- Dependencies must reference existing feature files. A `depends_on` value of `foo` requires `foo.org` to exist in the same features directory.
- A feature cannot start implementation (transition to `in_progress`) until all its dependencies are `completed` or `in_progress`.

## Priority Levels

Features use a numeric priority scale from **P1** (highest) to **P10** (lowest).

| Priority | Meaning                               |
| -------- | ------------------------------------- |
| P1       | Must-have for MVP, blocks everything  |
| P2       | Critical for first release            |
| P3       | Important for first release           |
| P4       | Expected functionality                |
| P5       | Standard feature, moderate importance |
| P6       | Nice to have, can defer               |
| P7       | Low priority                          |
| P8       | Very low priority                     |
| P9       | Backlog                               |
| P10      | Explicitly de-prioritized             |

## Status Lifecycle

```
proposed --> approved --> in_progress --> completed
    |            |            |
    +--- deferred at any point ---+
```

- **proposed**: Initial state when the feature is discovered during research.
- **approved**: User has reviewed and confirmed this feature should be built.
- **in_progress**: An agent session is actively implementing this feature.
- **completed**: All acceptance criteria are met and verified.
- **deferred**: Explicitly de-prioritized by the user; may be revisited later.
