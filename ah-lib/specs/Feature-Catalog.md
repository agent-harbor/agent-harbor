---
title: Feature Catalog
status: Draft
last_updated: 2026-04-24
---

# Feature Catalog

## Summary

A Feature Catalog is a navigable wiki of small org-mode files, one per feature, stored in `specs/Public/<Project>/features/`. The dependency graph is derived by parsing `depends_on` links across files. An auto-generated `Feature-Index.org` provides the full overview.

The Feature Catalog is used during the research phase of long-horizon task execution when a user requests a new project (e.g., "Build me a clone of product P with features X, Y, Z"). It captures the complete feature surface of a project, enables user prioritization, and feeds into milestone planning for implementation.

## Goals

- Capture all features a project needs with their dependencies
- Enable user prioritization of features
- Map features to milestones for implementation planning
- Provide a visual dependency graph in the WebUI
- Support iterative refinement during the research phase
- Produce machine-parseable documents compatible with Agent Harbor's existing spec and milestone infrastructure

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
  - `:priority:` -- `P1` through `P10` (P1 = highest, P10 = lowest/de-prioritized)
  - `:complexity:` -- `trivial` | `low` | `medium` | `high` | `very_high`
  - `:depends_on:` -- space-separated feature file basenames (without `.org`)
  - `:milestone:` -- milestone ID this feature is assigned to (optional)
  - `:estimated_effort:` -- rough effort estimate (optional)
- A **short description** paragraph after the properties drawer (**max 280 characters** — one concise paragraph summarizing what the feature does and why)
- `* Acceptance Criteria` section with checklist items (**5-10 items**, each **max 120 characters**)
- `* Technical Description` section (optional) — free-form technical content with no length limit.
  This is where detailed architecture decisions, implementation approaches, trade-offs,
  and diagrams belong. Displayed as a full-screen view in the WebUI when the user dives
  into a feature. Can contain code blocks, lists, and any org-mode formatting.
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

#+BEGIN_SRC
  ┌──────────┐    WebSocket     ┌──────────────┐    Redis PubSub    ┌──────────┐
  │ Client A │ ◄──────────────► │   WS Server  │ ◄────────────────► │ Client B │
  └──────────┘                  │  (stateless)  │                   └──────────┘
                                └──────┬───────┘
                                       │ persist
                                       ▼
                                ┌──────────────┐
                                │  PostgreSQL   │
                                │ (Y.Doc blobs) │
                                └──────────────┘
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

Agents and tooling should never manually edit `Feature-Index.org`; it is always derived from the individual feature files.

## Dependency Rules

- No circular dependencies. Cycles are detected and reported as errors during validation.
- Dependencies must reference existing feature files. A `depends_on` value of `foo` requires `foo.org` to exist in the same features directory.
- A feature cannot start implementation (transition to `in_progress`) until all its dependencies are `completed` or `in_progress`.
- Validation is performed via `ah lint --feature-catalog` or `ah feature-catalog validate`.

## Priority Levels

Features use a numeric priority scale from **P1** (highest) to **P10** (lowest). The user can click the priority badge directly in the feature catalog table to cycle through values — no need to open the detail panel.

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

### Priority Scale Precision

The feature catalog UI supports a **configurable precision** setting that controls how many priority levels are shown:

- **Coarse (default)**: Shows P1, P3, P5, P7, P10 — five levels, similar to critical/high/medium/low/deferred
- **Fine**: Shows all P1-P10 — ten levels for precise ordering

The precision setting is stored per project and can be toggled in the feature catalog header. Regardless of the UI precision, the underlying `:priority:` property always stores the full P1-P10 value.

### Inline Priority Control

Priorities are adjusted by **click-and-drag** on the priority badge: click and drag up to increase priority (lower number), drag down to decrease priority (higher number), like numeric value scrubbing in Figma. The cursor changes to a grab hand. A highlight ring shows the preview value during drag. The change is persisted immediately with no confirmation dialog.

Alternatively, clicking the badge without dragging opens a compact inline selector:

- In **coarse** mode: 5 clickable options (P1, P3, P5, P7, P10)
- In **fine** mode: 10 clickable options (P1-P10)

### Sorting Behavior

When priorities change, the table does **not** re-sort immediately — the user can adjust multiple priorities without the list jumping around. Instead:

- On each page load, features are topologically sorted by dependency order within priority groups (higher priority first)
- A **"Sort now"** button in the header re-applies the topological sort on demand
- This allows the user to adjust priorities of several items, then check how the changes affect the implementation order by clicking "Sort now"

### Detail Sidebar

Clicking a feature row opens a description sidebar on the right. The divider between the table and the sidebar is **draggable**, allowing the user to adjust the split to their preference. The sidebar width is persisted per session.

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

## Research Phase Integration

During the [Spec-Writing](Spec-Writing.md) strategy's research phase:

1. `ah research` commands discover broad feature categories from the user's project description.
2. Each discovered feature gets its own `.org` file in the features directory with `status: proposed`.
3. Follow-up `ah research` and `ah ask` commands flesh out each feature's description, acceptance criteria, and dependency links.
4. Repomix bundles are used with `ah ask --deep-think` to find contradictions, missing features, and dependency gaps.
5. `Feature-Index.org` is regenerated after each batch of changes via `ah feature-catalog rebuild-index`.
6. The feature catalog is presented in the WebUI for user review and prioritization.

## Planning Phase Integration

Once the user has reviewed and prioritized features:

1. Features are grouped into milestones based on dependencies and priorities. A milestone should contain features whose dependencies are satisfied by prior milestones.
2. Each [milestone file](Milestones-Files.md) references the features it implements via a `:features:` property in its Document-level PROPERTIES drawer.
3. Acceptance criteria from feature files become verification entries in the corresponding milestone tasks.
4. The `ah milestone create-from-features` command automates this mapping, producing `.milestones.org` files that respect the dependency ordering.

## WebUI Integration

The Feature Catalog is visualized as an interactive dependency graph in the WebUI:

- Each feature is a node displaying the feature name, a status indicator, a priority badge, and a complexity badge.
- Dependency edges are drawn as SVG lines between nodes.
- The user can change a feature's priority via an inline dropdown on each node.
- Clicking a feature node opens a detail panel showing the full description and acceptance criteria.
- Nodes are colored by status: gray for proposed, blue for approved, cyan for in_progress, green for completed, dim for deferred.
- The graph layout uses topological ordering with lane assignment, following the same algorithm used by SessionGraph in the existing WebUI.

## CLI Commands

```
ah feature-catalog init <project>       Create features directory structure
ah feature-catalog add <name>           Create a new feature file from template
ah feature-catalog rebuild-index        Regenerate Feature-Index.org
ah feature-catalog validate             Check for cycles, missing deps, format errors
ah feature-catalog prioritize           Interactive priority assignment (TUI)
ah feature-catalog to-milestones        Generate milestone files from prioritized features
```

## References

- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
- [Spec-Writing.md](Spec-Writing.md)
- [Milestones-Files.md](Milestones-Files.md)
