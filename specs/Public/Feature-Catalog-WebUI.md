---
title: Feature Catalog — WebUI and CLI Integration
status: Draft
last_updated: 2026-04-24
---

> This document covers WebUI and CLI integration for Feature Catalogs.
> For the file format specification used by agents, see `ah-lib/specs/Feature-Catalog.md`.

# Feature Catalog — WebUI and CLI Integration

## Goals

- Capture all features a project needs with their dependencies
- Enable user prioritization of features
- Map features to milestones for implementation planning
- Provide a visual dependency graph in the WebUI
- Support iterative refinement during the research phase
- Produce machine-parseable documents compatible with Agent Harbor's existing spec and milestone infrastructure

## Priority Scale Precision

The feature catalog UI supports a **configurable precision** setting that controls how many priority levels are shown:

- **Coarse (default)**: Shows P1, P3, P5, P7, P10 — five levels, similar to critical/high/medium/low/deferred
- **Fine**: Shows all P1-P10 — ten levels for precise ordering

The precision setting is stored per project and can be toggled in the feature catalog header. Regardless of the UI precision, the underlying `:priority:` property always stores the full P1-P10 value.

## Inline Priority Control

Priorities are adjusted by **click-and-drag** on the priority badge: click and drag up to increase priority (lower number), drag down to decrease priority (higher number), like numeric value scrubbing in Figma. The cursor changes to a grab hand. A highlight ring shows the preview value during drag. The change is persisted immediately with no confirmation dialog.

Alternatively, clicking the badge without dragging opens a compact inline selector:

- In **coarse** mode: 5 clickable options (P1, P3, P5, P7, P10)
- In **fine** mode: 10 clickable options (P1-P10)

## Sorting Behavior

When priorities change, the table does **not** re-sort immediately — the user can adjust multiple priorities without the list jumping around. Instead:

- On each page load, features are topologically sorted by dependency order within priority groups (higher priority first)
- A **"Sort now"** button in the header re-applies the topological sort on demand
- This allows the user to adjust priorities of several items, then check how the changes affect the implementation order by clicking "Sort now"

## Detail Sidebar

Clicking a feature row opens a description sidebar on the right. The divider between the table and the sidebar is **draggable**, allowing the user to adjust the split to their preference. The sidebar width is persisted per session.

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

## References

- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
- [Spec-Writing.md](Spec-Writing.md)
- [Milestones-Files.md](Milestones-Files.md)
- [Feature-Catalog.md (agent-facing spec)](../../ah-lib/specs/Feature-Catalog.md)
