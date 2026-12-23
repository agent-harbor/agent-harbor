---
title: Specialized Spec Renderers
status: Implemented
last_updated: 2026-11-25
---

<!-- cspell:words SSR requirement requirements prioritise prioritised reprioritised Prioritising braket -->

# Specialized Spec Renderers

> **Status:** ✓ Implemented in the WebUI (2026-11-24). The registry, the Feature Catalog
> renderer and the Milestones renderer are built in the WebUI's right sidebar
> (`webui/app/src/components/changes-sidebar/spec-renderers/`, the shared
> `FeatureCatalog` and `MilestoneTracker`). The REST server serves what they
> read today (the review record and the session file route). Its edits of a
> catalog (priorities, a feature's status) are UI actions
> ([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md)): the
> WebUI side is built, the route and the executor side are not.

## Summary

Some spec files have a structure their format spec defines, and a reviewer
reads them better through a view built for that structure than as prose or
as a diff. This spec defines how the Specs tab of the right sidebar
([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md) RS-REQ9,
[Design-System/WebUI/right-sidebar.md](Design-System/WebUI/right-sidebar.md)
RSB-24) recognises such a file, which renderer shows it, how the operator
switches between it and the source, and how the session's change to the
file shows inside the specialized view. It then gives the design of each
built renderer, starting with a rethought Feature Catalog.

The operator, 2026-11-24:

> Something that I haven't talked much about now is that certain
> specification files will have custom rendering in the "Spec" sidebar
> section. The "Features Catalog" file are an example of this. When a session
> has produced such a file, it should render with the specialized interface
> we have developed for it. Please note that the current design can be
> considered extremely provisional and I would welcome any design improvement
> that you can deliver after potentially rethinking the whole functionality.

and, as a standing rule, "reduce the proliferation of duplicated code and
alternative implementations": each kind has one renderer, used wherever the
kind shows.

## Inventory: the file kinds with a structure of their own

| Kind                       | Format spec (detection)                                                                                                                  | Existing or specified UI                                                                                                                                                      | Renderer here                 |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- |
| Feature catalog            | [Feature-Catalog.md](../ah-lib/specs/Feature-Catalog.md): `specs/<Project>/features/*.org`, a `* Feature` drawer, `Feature-Index.org`    | [Feature-Catalog-WebUI.md](Feature-Catalog-WebUI.md) (dependency graph, priority scrubbing, precision, milestones); a Storybook-only prototype until now                      | **Built** (SSR-REQ9..13)      |
| Milestones and plan        | [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md): `.milestones.org`, `.plan.org`, `* Milestones` with `** <ID>: <Name>`        | The shared `MilestoneTracker` (the milestones popup); Tests and Implementation Details tabs read its Verification and Implementation Details (RS-REQ5, RS-REQ6)               | **Built** (SSR-REQ14)         |
| requirement cards in specs | [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md) § Derivation rules: `### <NS>-REQ<n>` headings                          | The Requirements tab's cards (`AreqCard`, RS-REQ9); the workspace index's requirement list ([Workspace-Index.md](Workspace-Index.md) WSIX-REQ4)                               | Specified: stays in its tab   |
| Issue files                | [Issue-Files.md](../ah-lib/specs/Issue-Files.md): `issues/*.org`, the required drawer                                                    | The workspace index's issue detail (org → Markdown, WSIX-REQ4). Not a spec by the record's category rule (only `specs/` and `milestones/`), so it never reaches the Specs tab | Specified: workspace index    |
| Refinement ledger          | [Spec-Writing.md](Spec-Writing.md) § The refinement ledger (`ah spec status`)                                                            | CLI rendering only                                                                                                                                                            | Candidate                     |
| Coverage ledger            | [Feature-Catalog.md](../ah-lib/specs/Feature-Catalog.md) § How a catalog is produced (`ah research status`)                              | CLI rendering only                                                                                                                                                            | Candidate                     |
| Decision records           | Prose convention (`*-Decision*.md`, `.decisions.md`, e.g. [Iterative-Planning-Decisions.md](Iterative-Planning-Decisions.md)); no format | None                                                                                                                                                                          | Plain view (no format to key) |
| Manager journal            | [manager-journal.schema.toml](../ah-lib/specs/manager-journal.schema.toml)                                                               | None; not under `specs/`                                                                                                                                                      | Out of the Specs tab          |

The two built renderers are the two kinds a session most often produces in
the Specs tab: every campaign writes a milestones file, and a research
session writes a catalog.

## Requirements

### SSR-REQ1: A file's kind comes from what its format spec defines

The kind of a changed spec file is decided by the path convention its format
spec defines, then confirmed by the format's own markers once the file is
read; nothing is guessed from prose.

- **Feature catalog:** an `.org` file under a `features/` directory
  (`specs/<Project>/features/`), whose content has a `* Feature` heading with
  `:priority:` or `:status:` in its drawer; `Feature-Index.org` belongs to
  its catalog.
- **Milestones:** a `.milestones.org` or `.plan.org` file, or an org file in
  the legacy `specs/` location with a `* Milestones` section holding
  `** <ID>: <Name>` headings.
- A path match whose content lacks the markers falls back to the plain view
  (SSR-REQ3). Every other file is Markdown, org or text by its extension.

### SSR-REQ2: The Specs tab lists documents, a catalog as one

The Specs tab's "Spec changes" block has one card per **document**: a file,
or a feature catalog's directory, whose changed feature files and index are
one document however many of them changed ("7 files changed: 3 added, 3
modified, 1 deleted"). The specialized documents come first in each group;
a card names its kind as a chip ("Feature catalog", "Milestones") and the
whole card opens the document (SSR-REQ4). The rest of the card is RSB-24's.

### SSR-REQ3: A registry of renderers, with the plain view as the fallback

Renderers are entries of one registry keyed by kind, each with a label and
a render function over the loaded document. A kind without an entry renders
in the **plain view**: Markdown through the shared safe renderer, an org
file through the org → Markdown conversion the workspace index uses, any
other text as preformatted text. Adding a kind is adding its detection
(SSR-REQ1) and its entry; the Specs tab does not change.

### SSR-REQ4: An opened document switches between its renderer, the diff and the source

An opened document fills the Specs tab under the tab bar and the filter box
(they stay), with a header holding **← Specs** (back to the cards), the
document's path, its kind chip, and a segmented switch of three views:

1. **Rendered** — named after the renderer ("Feature catalog",
   "Milestones"), or "Rendered" for the plain view. The default.
2. **Diff** — the session's change to the document's files, in the same
   changed-files panel every tab uses (RSB-28: no second diff viewer).
3. **Source** — the file as the session has it now; a catalog adds a file
   picker (the index and every feature file), and a renderer can open a
   file there directly (a feature's "Source").

The filter box's text narrows the renderer (a catalog's features, a plan's
milestones). The opened document follows the poll: a new record reloads it
only when its files' patches changed, and the renderer keeps its state
(selection, the edits' states, staged comments) across the reload.

### SSR-REQ5: The session's change is shown inside the specialized view

A renderer shows what the session changed in its own terms, not as lines:

- each item the session **added**, **changed** or **removed** carries a
  chip in the change's tone (success, brand, error) that names it in words
  ("new", "changed", "P3 → P7", "removed"); a
  changed item's detail lists the fields that moved ("Priority P5 → P2",
  "Depends on +websocket-infrastructure", "Acceptance criteria +2");
- removed items stay visible in a "Removed" group, struck through;
- a header line sums it up ("This session: 3 added · 2 changed (2
  re-prioritised) · 1 removed");
- a **Changes only** toggle narrows the view to the changed items.

When the file before the change is unknown (SSR-REQ7), a changed file's
items are marked **edited** without fields, and the Diff view carries the
lines.

### SSR-REQ6: The data path is the review record and the session file route

The document's files and their patches come from the scope's review record
(`spec_files`, RS-REQ9). The files' text comes from the session file route
(`GET /api/v1/sessions/{id}/files/content/*path`), the same reader the Tests
and Implementation Details tabs read milestones files with
(`ChangesApi.readFile`). A catalog also reads the feature files the session
did not change, found through its `Feature-Index.org` (the file route reads
a path; it does not list a directory). Without the route, an added file
renders whole from its patch and a modified one reports that it could not be
read; a file that fails is listed above the view, and the rest renders.

### SSR-REQ7: The file before the change is the file now with its patch undone

The before of a modified file is its current text with the record's patch
reversed; of a deleted file, the patch's removed lines; an added file has
none. A patch that does not apply to the current text (the file moved on
since the record) gives no before, never a wrong one (SSR-REQ5's
**edited**).

### SSR-REQ8: Every renderer has a stand-in and stories

The changes stand-in has a research session that produced a feature catalog
(`createFeatureCatalogSessionFixture`): `specs/Whiteboard/features/` in the
real file format, before and after, with features added, changed and
removed and the index rebuilt; a milestones file advanced; a Markdown
overview added; and its workspace served by `readFile`. Storybook shows the
card list, each renderer, the Diff and Source views, the narrow (320 px) and
maximized (1400 px) sidebar, in dark and light
(`Changes/Spec Renderers`).

## Feature catalog

### What the operator does there

[Feature-Catalog-WebUI.md](Feature-Catalog-WebUI.md)'s goals, in the order
a reviewer of a research session meets them: read the features, see what
the session changed, prioritise, check the dependencies, and map features to
milestones. The prototype (a dense table with a draggable split, a
design-structure-matrix model it never drew, 8–10 px type) is replaced; the
sidebar renderer and any page that embeds a catalog use the one shared
`FeatureCatalog`.

### SSR-REQ9: Three views over one catalog, one detail

A header (the project's name; features, approved, done, developer-stated
counts; SSR-REQ5's summary line) and a toolbar that wraps rather than clips:
the view switch **List | Graph | Milestones**, the precision switch **5
levels | 10**, **Changes only**, and **Sort now** when a priority changed
since the last sort.

- **Narrow** (below 760 px of the catalog's own width, the default sidebar):
  one column; a selected feature's detail opens inline under its row (List,
  Milestones) or under the graph.
- **Wide** (the widened or maximized sidebar): the view and a 300–380 px
  detail column side by side; the detail column says what selecting shows
  until a feature is selected.

Each row is two lines at the type floor or above: the priority badge, the
status dot, the title, a ◆ for a developer-stated feature (`:origin:
developer`, authoritative), the change chip and the comment button
(SSR-REQ16); then the status word, complexity, milestone, "needs N" and
"unblocks N".

☐ Amended (operator, 2026-11-24): "I don't understand what the braket-like
symbols near the left edge of the feature catalog listing are for. I think
they can be removed." They were a 2 px left rule in the change's tone on a
rounded row (green added, brand changed, red removed), repeating the change
chip on the same row. They are removed from the rows and the graph's nodes;
the chip carries the change, in words.

### SSR-REQ10: Prioritising writes the file at once, with conflicts handled

☐ Amended (operator, 2026-11-25), replacing "staged, then sent to the
Manager as one turn": "Write directly, but come up with some mechanisms that
will try to deal with potential races. You also have to keep in mind that the
files are on another computer." A priority change, and a feature's status
change, are **UI actions**
([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md)): routed to
the process that holds the session, applied there as a structural edit of the
feature's drawer with optimistic concurrency, and announced to the session's
agent through `ah agent notifications`.

- **Precision** (Feature-Catalog-WebUI.md § Priority Scale Precision):
  coarse groups the list under P1–P2, P3–P4, P5–P6, P7–P9 and P10 (Critical,
  High, Medium, Low, Deferred) and its picker offers P1, P3, P5, P7, P10;
  fine groups and offers all ten. A badge always shows the stored value. The
  setting is kept per catalog directory in the browser.
- **Changing a priority:** drag the badge up or down (one level per 14 px),
  press ↑ / ↓ on it, or click it for the picker. The detail also has a
  **status** menu (proposed, approved, in progress, completed, deferred).
- **Rows do not jump** (§ Sorting Behavior): the list keeps its order and
  groups until **Sort now**, which re-applies priority groups in dependency
  order.
- **Written, with its state on the row** (UIA-REQ10): **saving…** while the
  action is in flight; **was P7 · saved** once the holder applied it; on a
  conflict (the agent changed the same field since the catalog was read, or
  overwrote the edit afterwards) the value the file holds, what the operator
  set, **Re-apply** and **Keep**; when the session's machine cannot be reached,
  **not saved**, the file's value unchanged, **Retry** and **Dismiss**. Nothing
  is queued for later (UIA-REQ8).
- Without the action service (a wrapper client that predates it) priorities
  are read-only.

### SSR-REQ16: Comment on a feature, a criterion or a selection, in the same turn

The operator, 2026-11-24: "There should be an easy way to comment on the
items in the feature catalog."

- **From the list:** every row has a comment button (a speech bubble at its
  right end, shown on hover and keyboard focus, always where nothing hovers,
  and with the count once the feature has staged comments). It opens the
  composer under the row, on the whole feature, without opening the feature.
- **From the detail:** **Comment** in the detail's header comments on the
  text selected inside the feature, or on the whole feature when nothing is
  selected (the requirement card's Comment, RS-REQ11); every acceptance criterion
  has its own comment button, whose composer opens under that criterion with
  the criterion quoted.
- **The composer** is the changes sidebar's one comment composer (the requirement
  card's and the range popover's, RSB-22/23): the quote, the comment, "To
  the Manager, sent with your other comments", **Cancel** and **Add**; Escape
  cancels and Ctrl/⌘+Enter adds.
- **Staged, then sent as one turn:** an added comment joins the staged
  review — the detail lists the feature's comments under "Your comments · not
  sent", each removable, and the bar counts them ("2 comments not sent").
  **Send to the Manager** posts one operator turn, by the route every sidebar
  comment takes (`ChangesApi.sendToManager`, into the scope's Manager
  conversation or a new one, RS-REQ18); **Discard** drops them. A comment is
  an operator message, not a UI action (UIA-REQ9): priorities are written
  when set (SSR-REQ10) and are not in the turn.
- **The turn** names each comment's feature by its file id and title, in
  the requirement comments' phrasing:

  ```text
  Review of the feature catalog `specs/Whiteboard/features/`:

  Comments:

  - On `offline-mode` (Offline Mode): Is this needed for the first release?
  - On `real-time-collaboration` (Real-Time Collaboration), acceptance criterion "Two users see each other’s edits within 200 ms": Measured where?
  - On `canvas-engine` (Canvas Rendering Engine), regarding "WebGL2": Why not WebGPU?
  ```

Whether staged edits should be written to the files directly was decided by
the operator on 2026-11-25: priorities and fields are written (SSR-REQ10,
UI actions), comments stay messages.

### SSR-REQ11: The dependency graph is layered and traceable

The Graph view draws the DAG top to bottom: a feature's layer is its
longest dependency chain, and within a layer features sit under the mean of
what they depend on, then by priority (§ WebUI Integration's topological
ordering with lanes). Nodes carry the title, status dot, priority and change
chip; arrows point from a dependency to what needs it. Selecting a node
lights its transitive upstream (brand) and downstream (active tone) and dims
the rest. A wide layer scrolls inside the graph's frame. A dependency on no
file and a cycle (Feature-Catalog.md § Dependency Rules) show in a warning
banner over every view; a **priority inversion** (a feature that depends on
a lower-priority, unfinished one) is flagged on the row and explained in the
detail.

### SSR-REQ12: The milestone view shows the plan's ordering problems

The Milestones view groups features by `:milestone:` (natural order, then
"Not in a milestone") and flags each feature whose unfinished dependency is
in a later milestone or in none ("Needs Real-Time Collaboration, which is in
M3"), with a count on the group (§ Planning Phase Integration: a milestone's
dependencies are satisfied by prior milestones).

### SSR-REQ13: The detail is the whole feature file

The detail shows the title and file, the priority control, status, origin
("Developer-stated" or "Agent-proposed"), complexity, milestone and effort;
the session's changes (SSR-REQ5); the description; the acceptance criteria
with their checkboxes and the added ones marked; "Depends on" and "Needed
by" as links that select the feature; the Technical Description, Related
Specs and Notes rendered from org; and `:reported_by:`. **Source** opens the
feature's file in the Source view.

## SSR-REQ14: Milestones and plan files

The Milestones renderer shows the plan's title, the session's summary line
and the document's `:next_steps:`, then the shared `MilestoneTracker` (the
milestones popup's timeline; one implementation) with each milestone's id,
status as written (`partially_completed` included), deliverable rows and
dependencies, the current milestone marked, and SSR-REQ5's chips with a
detail line ("in progress → completed · 1 deliverable done"). Removed
milestones are listed struck through under it. Verification entries and
Implementation Details stay in their tabs (RS-REQ5, RS-REQ6), which read
the same file.

## SSR-REQ15: One implementation per kind

The sidebar's renderer of a kind is that kind's only UI component in the
WebUI: the Feature Catalog renderer is the shared `FeatureCatalog` (its
prototype's stories now show the same component), the Milestones renderer
the shared `MilestoneTracker`, the Diff view the changed-files panel, and the
plain view the shared Markdown renderer with the workspace index's org
conversion.

## Code

- Detection, documents: `spec-renderers/spec-kinds.ts`; registry:
  `spec-renderers/registry.tsx`; the opened document:
  `spec-renderers/SpecDocumentView.tsx`; data path:
  `spec-renderers/spec-document.ts`, `spec-renderers/patch.ts`; inputs:
  `catalog-source.ts`, `milestones-source.ts` (all under
  `webui/app/src/components/changes-sidebar/`).
- The catalog's view-model (parse, groups, graph, milestones, diff, the
  edits' states, `setFeatureProperty`): `webui/shared/src/viewmodel/feature-catalog-vm.ts`; its view:
  `webui/shared/src/components/task-details/FeatureCatalog.tsx`.
- The UI actions: `changes-sidebar/ui-actions.ts` (service, live client),
  `spec-renderers/catalog-edits.ts` (the renderer's edit states),
  `stand-ins/ui-actions.ts` (stand-in).
- Tests: `changes-sidebar/__tests__/spec-renderers.test.ts`,
  `changes-sidebar/__tests__/ui-actions.test.ts`,
  `changes-sidebar/__tests__/SpecRenderers.test.tsx`,
  `webui/shared/src/viewmodel/feature-catalog-vm.test.ts`.
