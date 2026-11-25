---
title: Feature Catalog — WebUI and CLI Integration
status: Draft
last_updated: 2026-04-24
---

> This document covers WebUI and CLI integration for Feature Catalogs.
> For the file format specification used by agents, see `ah-lib/specs/Feature-Catalog.md`.

# Feature Catalog — WebUI and CLI Integration

> **WebUI design (2026-11-24).** The catalog's WebUI is the Feature Catalog
> renderer of [Specialized-Spec-Renderers.md](Specialized-Spec-Renderers.md)
> (SSR-AREQ9..SSR-AREQ13): a session's catalog opens in the right sidebar's
> Specs tab with List, Graph and Milestones views and one detail, the
> session's changes marked. That spec governs where it differs from the
> sections below; it amends three of them: priority changes are written at
> once as UI actions routed to the session's executor, with conflicts shown
> on the row ([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md);
> amended 2026-11-25, replacing the staging of 2026-11-24; § Inline Priority
> Control), the detail is inline when narrow and a column
> when wide rather than behind a draggable divider (§ Detail Sidebar), and
> the graph is a layered DAG with an upstream/downstream trace (§ WebUI
> Integration).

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

Priorities are adjusted by **click-and-drag** on the priority badge: click and drag up to increase priority (lower number), drag down to decrease priority (higher number), like numeric value scrubbing in Figma. The cursor changes to a grab hand. A highlight ring shows the preview value during drag. The change is persisted immediately with no confirmation dialog, as a UI action applied by the session's executor with optimistic concurrency ([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md)): a concurrent change by the agent shows as a conflict on the row, never as a silent overwrite.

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

## Extensions & Marketplace (WebUI)

The WebUI surfaces [Extensions](Extensions.md) — the unified add-on unit bundling
agent-affecting pieces (skills / MCP servers / credentials / agent plugins) and
workspace UI surfaces (`[[ui_plugins]]`) — through an in-app Marketplace and
per-scope configuration editors.

> **Definitive UI source.** [Extensions-Marketplace-WebUI.md](Extensions-Marketplace-WebUI.md)
> is the definitive specification for the Extensions Marketplace WebUI — every
> screen, the exact REST endpoint each calls, the schema-driven forms, the
> MVVM/state architecture, and the OSS/commercial gating boundary. This section
> is a summary; that document governs on any conflict.
>
> **OSS/commercial boundary.** The marketplace **framework** is OSS-available in
> the WebUI (single-tenant tenant-zero): browse/search, Extension detail, install +
> enable/disable of free & OSS Extensions, the schema-driven options editor, the
> per-scope default editors, the launch toggle, the disabled card, and
> self-hosted-admin catalog management. Only the **paid-Extension
> purchase/entitlement flow** (Stripe) and the **multi-tenant admin** (tenants
> other than the local one) are commercial-gated behind `PlatformOnly`. This
> **re-gates** today's `portal/marketplace.tsx`, which currently wraps the whole
> marketplace route in `<PlatformOnly feature="billing">`: under the unified
> model the OSS marketplace renders the real browse/install/manage UI, and only
> the purchase/entitlement + multi-tenant bits stay gated.

### In-App Marketplace Browse & Install

- The **Marketplace** view browses the offered catalog (the signed registry plus
  the admin-managed offered set, served by `GET /api/v1/marketplace/extensions`).
  Each card renders the Extension's `title`, `readme` (long-form markdown),
  description, version, and — as the trust/audit surface — its declared
  capabilities: which MCP servers, which credential scopes, which network egress
  hosts.
- **Install in-product** lands both the Extension's agent pieces and its
  `[[ui_plugins]]` under the **one install path**; the installed Extension then
  appears in the effective default set and (for UI-plugin Extensions) renders into
  the WebUI surfaces the Plugin Framework defines.
- An admin reloads the offered catalog live via the general admin-gated config
  reload (`POST /api/v1/config/reload`, its `marketplace` subsystem); the browse view
  reflects the added/removed diff without a server restart.

### Per-Extension Options Editor (schema-driven form)

The **first schema-driven form in the product**: the WebUI renders an Extension's
`[[options]]` schema (returned by `GET /api/v1/extensions/{name}`) into a typed form —
one control per option, typed `string` / `bool` / `int` / `enum` / `secret-ref`,
enforcing `required` and `enum` constraints. A `secret-ref` option resolves to a
vault credential picker rather than a plaintext field. Saving writes the stored
option values at the chosen scope via `PUT /api/v1/extensions/{name}/options`.

### Per-Workspace / Per-Repository Default Editors with a Scope Picker

- A **scope picker** (`tenant` / `team` / `workspace` / `repo`) selects which
  enabled set is being edited. The editor toggles Extensions into or out of that
  scope's enabled set and edits their per-scope option overrides, writing the
  `extensions.<name>.enabled` (and `extensions.<name>.options.<key>`) keys of the `extensions`
  config fragment via `PUT /api/v1/extensions/defaults`.
- Repository-scope enablement propagates to every workspace that includes the
  repo; the effective default for a task is the union of the tenant / team /
  workspace / repo enabled Extensions (a union by construction of the per-extension keys).

### Per-Task Extensions Toggle in the Launch Dialog

The task-launch dialog gains a **session-affecting Extensions toggle**: a checklist
of the in-scope `affects_sessions = true` Extensions, each toggled on/off for this
task (mapping to the `CreateTaskRequest.extensions` `with` / `without` selection,
removals winning). Selecting an Extension expands its schema-driven options form for
per-task option overrides. Per-role selection attaches Extensions to a session-loop
role or review role.

### Disabled-Extension Card & Remediation

When an admin removes an offered Extension, dependent enablement rows transition to
`state = disabled` (retained, not deleted). The WebUI renders the Extension as a
**disabled card**: a session-affecting disabled Extension is shown greyed and is
never injected; a `[[ui_plugins]]` disabled Extension renders the card **in place of
its live surface**, displaying the admin-supplied remediation — the
`remediationFile` markdown when set, else the inline `remediation` string — so the
user sees what to do rather than a broken panel.

## References

- [Specialized-Spec-Renderers.md](Specialized-Spec-Renderers.md)
- [Extensions.md](Extensions.md)
- [Extensions-Marketplace-WebUI.md](Extensions-Marketplace-WebUI.md)
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
- [Spec-Writing.md](Spec-Writing.md)
- [Milestones-Files.md](Milestones-Files.md)
- [Feature-Catalog.md (agent-facing spec)](../ah-lib/specs/Feature-Catalog.md)
