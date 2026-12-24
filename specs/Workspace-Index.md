---
title: Workspace Index (issues and requirements per workspace)
status: Partly implemented (WebUI built; the daemon's index pending)
last_updated: 2026-12-05
---

<!-- cspell:words uncarded preseve accordeon visibile breadcrumps taskdetails -->

# Workspace Index

## Summary

The operator, 2026-11-23 (verbatim):

> In the workspace selector popup, there should be counters showing the number
> of issues per workspace and the number of outstanding/unimplemented AReqs. If I
> click these counters, I should be taken to a page where I can browse them.

This document specifies those counters, the browse page they lead to, and the
rules that decide what is counted. The data comes from **the daemon's in-memory
index** of the workspace's checkout
([Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](Agentic-Issue-Tracking.md#the-daemons-in-memory-index)):
the issue files under `issues/` ([Issue-Files.md](../ah-lib/specs/Issue-Files.md)),
the requirement cards in `specs/**/*.md`, and the milestones files that cite them,
served by the workspace index endpoints of
[REST-Service/API.md → Workspaces](REST-Service/API.md#workspaces). The files
stay the source of truth; nothing here is a record store.

**Relation to its neighbors.**

- The [Workspace Feed](Workspace-Feed.md) reports **changes** (an issue file
  appearing or disappearing in a commit). The index reports **the current
  state** of the same files. The two agree on what an issue is: one file under
  `issues/`, open while it exists (Issue-Files.md § "Closure Is Deletion").
- The [requirement ledger](Manager-Agent.md#fm-req42-the-requirement-lifecycle) computes every
  requirement's full lifecycle across branches and release tags. The index computes the
  part of that lifecycle one checkout can answer (WSIX-REQ6) and uses the
  ledger's stage names for it, so a number in the selector never contradicts the
  ledger's own.

## Implementation Status

| Surface                                                 | Status                                                                                                                                                          |
| ------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Counters in the workspace selector (WSIX-REQ1, 2)       | ✓ implemented in the WebUI (`WorkspaceSwitcher`, `WorkspaceIndexCounters`); against a daemon without the endpoints a count is unknown and not shown (WSIX-REQ2) |
| Browse page `/workspaces/:id/issues` and `/areqs` (3–4) | ✓ implemented in the WebUI (`WorkspaceIndexPageView`, `workspace-index-page-vm.ts`)                                                                             |
| Status rules (WSIX-REQ5, 6)                             | ✓ implemented in the daemon's index (`crates/ah-rest-server/src/workspace_index.rs`, 2026-11-25)                                                                |
| Counters in the breadcrumb (8)                          | ✓ implemented in the WebUI (2026-11-24; TOP-60..TOP-62)                                                                                                         |
| Endpoints (WSIX-REQ7)                                   | ✓ implemented (`handlers/workspace_index.rs`), tested by `crates/ah-rest-server/tests/workspace_index.rs` (2026-11-25)                                          |

The operator asked for WSIX-REQ1..4 and 8 (2026-11-23 and 2026-11-24), so
their cards are `[status:approved]`; the ledger reads them `implemented` once a
completed milestone cites them. WSIX-REQ5..7 are built (2026-11-25) and keep
`[status:proposed]` until the operator approves them.

## Requirements

### WSIX-REQ1: Each workspace in the selector popup shows its issue count and its outstanding-requirement count `[status:approved]`

Origin: operator, 2026-11-23 (the words quoted in § Summary).

Every row of the workspace selector popup (the dropdown of
[WebUI-PRD.md → Workspace Navigation](WebUI-PRD.md#workspace-navigation), the first
breadcrumb item of every page, TDP-REQ2) shows two counters after the
workspace's name:

- **issues**: the workspace's live issues (WSIX-REQ5), with an issue glyph;
- **AREQs**: its outstanding requirements (WSIX-REQ6), with a requirement glyph.

Each counter is a link with an accessible name that says what it counts
(`809 live issues`, `423 outstanding AREQs`) and a tooltip that breaks the number
down by status. The counters use the shared design tokens (`text-muted`,
`bg-surface-hover`, `border-bdr-subtle`) and are legible in both themes.

Observed (☐ not yet): in the selector story with counters, each row shows both
counters, and a screen reader names them as above.

### WSIX-REQ2: A count that is not known is not shown `[status:approved]`

While a workspace's counts load, its row shows a skeleton in the counters' place,
of the counters' width, so the row does not shift when they arrive. When the
counts cannot be had (the server does not host that workspace's checkout, the
request failed, or the workspace has no `issues/` directory and no spec file),
the row shows **nothing** in their place: never `0`, never `?`, never an error in
the popup. A count of zero that **is** known is shown as `0`.

The selector asks for counts when the popup opens, once per workspace, and keeps
them for the popup's lifetime; it never asks while the popup is closed.

Observed (☐ not yet): a vitest renders a row whose counts are loading (a
skeleton with `aria-busy`), one whose counts failed (no counter, no skeleton),
and one whose counts are zero (`0 live issues`).

### WSIX-REQ3: Clicking a counter opens the browse page on the matching tab and closes the popup `[status:approved]`

Clicking the issues counter goes to `/workspaces/:id/issues`, and the requirements
counter to `/workspaces/:id/areqs`, where `:id` is the workspace's identity
(`ws_<ULID>`). The popup closes. Clicking a counter does **not** switch the
current workspace; clicking elsewhere in the row still does. The counters are
ordinary links, so a middle click opens the page in a new tab.

Observed (☐ not yet): a vitest clicks the requirements counter of a non-current
workspace and sees the link's target, the popup closed and no `onSwitch` call.

### WSIX-REQ4: The browse page lists, filters, sorts and shows one item in detail `[status:approved]`

The operator, 2026-11-23, reviewing the first version (verbatim): "The search in
the upper right corner should remain global (i.e. the same control and behavior
we use on the task details page). You can introduce a filter box with the
typical "Type ? for help" and auto-completion menu for filtering the listings on
the page. Make sure you are not making up a design that the implementation
cannot deliver as specified. The metadata for requirements is quite light and they are
quite short in practice. […] I think we can keep the sidebar with running
sessions on the pages that list issues and areqs. This will preseve a bit more
the layout of the top bar (the sidebar buttons won't go away). The central
column will host the issues/areq and the changes sidebar will host the loaded
contents. Hiding then sidebars will allow the central column to display larger
cards in multiple columns. When the sidebar is not shown, the issues and requirement
can expand below their row/card as an accordeon menu."

`/workspaces/:id/issues` and `/workspaces/:id/areqs` are one page with two tabs,
in the task page's shell (TDP-REQ17):

- **the top bar** of the task page: the two sidebar toggles, the hamburger menu,
  the workspace selector as the first crumb, the tab's title, and the **global
  search** (`TopBarSearch`, the same control as the task and home pages; here it
  completes the Manager conversations and the sessions, as on the home page,
  WHOME-REQ7);
- **the left sidebar**: the running sessions and conversations
  (`WorkspaceSidebar`), as on the task and home pages;
- **the centre column**: the tab's items as cards, under the tabs, a **filter
  box** and a sort. The filter box is the sidebars' (`HistorySearch` over the
  shared filter language: `key:value`, comma alternatives, `-` negation, the
  `!` sigil for `status`, the `?` help menu and the value completion). Its keys
  are only fields the index serves: issues `status`, `area`, `recorded`,
  `observed` (`:observed_in:`); requirements `status`, `spec`, `milestone`; free words
  match the rest (an issue's name, title and `:status:` text, a requirement's id,
  title, text and tag). The issue tab opens on `!filed,provisional,open,in_progress`
  and the requirement tab on `!proposed,approved,planned`, written in the box. The sort:
  issues by recorded date (newest first, the default), title or status; requirements by
  id (the default), spec file or status;
- **the right sidebar** (the changes sidebar's place): the selected item's
  contents, an issue's org file rendered (headings, the drawer as a property
  table, source blocks as code, links), or a requirement's card text, its spec file and
  line, the milestones citing it and the spec section it sits in;
- with **the right sidebar hidden**, a click on a card (or Enter on the selected
  card in the list) opens the right sidebar with that item loaded, as a click
  does with the sidebar open; with **both sidebars hidden**, the cards flow
  into as many columns as the width holds (at least 20 rem each). Amended
  (operator, 2026-11-24, verbatim): "I've changed my mind regarding the behavior of clicking an issue or requirement while the sidebar is collapsed. This should just open the sidebar". This reverses the
  accordion of 2026-11-23 (the selected card's contents opening under its row
  of cards), which is removed;
- **the keyboard**: `j`/`k` (and `←`/`→`) move the selection one card, `↑`/`↓`
  one row of cards, Enter (from the list) opens the selected card in the right
  sidebar, `/` focuses the filter box, `Escape` closes the selection, `[` and
  `]` switch tabs; in both layouts;
- **both themes**, through the shared tokens only.

A card shows only what its item carries: an issue its status, title, `:area:`
and `:recorded:`; a requirement its status, id, title, the card's short text, its spec
file and line, and the id and status of each milestone citing it. The selected
item is in the URL (`?item=<name or id>`).

Observed (☐ not yet): the browse page stories render each tab and the grid in
both themes, and `GridClickOpensSidebar` and `AreqsEnterOpensSidebar` play a
click and an Enter that open the right sidebar; unit tests filter, move the
selection with the keyboard, and open the sidebar from a click and from Enter
in the list (not from Enter elsewhere).

### WSIX-REQ5: The issue status rule `[status:proposed]`

An issue is a file `issues/*.org` of the workspace's checkout
([Issue-Files.md → File Naming and Location](../ah-lib/specs/Issue-Files.md#file-naming-and-location)).
Its status is the **first whitespace-delimited token** of its `:status:` property
(Issue-Files.md § "The qualifier"), lowercased, with trailing punctuation
(`:`, `;`, `,`, `.`) removed, and the legacy spelling `in-progress` read as
`in_progress`. It is then one of:

| Status          | Means                                                                                    |
| --------------- | ---------------------------------------------------------------------------------------- |
| `filed`         | the vocabulary's own (Issue-Files.md § "The states")                                     |
| `provisional`   | 〃                                                                                       |
| `open`          | 〃                                                                                       |
| `in_progress`   | 〃                                                                                       |
| `nonconforming` | any other token (`fixed`, `resolved`, `closed`, prose), or no `:status:` property at all |

**Live issues** are the first four. They are what the selector counts. A
`nonconforming` file is one Issue-Files.md says should not exist (closure is
deletion, and there is no terminal value); the index lists it under its own
status, with its full `:status:` text, rather than hiding it or counting it as
live, because hiding it would make the index disagree with `ls issues/` and
counting it would count defects their own files call fixed.

The index reads only `.org` files. A legacy Markdown issue (`issues/*.md`, from
before the migration of Issue-Files.md § "Planned Changes") is counted in
`legacyMarkdown` and not listed.

What it cannot tell: whether a file whose status says `open` describes a defect
that is still real. That is the file's claim, and the index reports it.

### WSIX-REQ6: The requirement status rule `[status:proposed]`

A requirement is a **card**: a `### <NS>-REQ<n>` heading in a Markdown file under
`specs/` of the workspace's checkout, running to the next heading of any level
([Task-Details-Review-Sidebar.md → Derivation rules](Task-Details-Review-Sidebar.md#derivation-rules),
the rule the ledger uses). An id written as a card twice keeps its first card in
path order.

Its status is the requirements ledger's stage (FM-REQ42), computed from the checkout
alone:

| Status        | When                                                                                                 |
| ------------- | ---------------------------------------------------------------------------------------------------- |
| `proposed`    | the heading carries `[status:proposed]`                                                              |
| `rejected`    | `[status:rejected]`                                                                                  |
| `withdrawn`   | `[status:withdrawn]`                                                                                 |
| `superseded`  | `[status:superseded by <ID>]`                                                                        |
| `approved`    | `[status:approved]`, or no recognized tag (the ledger's `untagged_stage`), and no milestone cites it |
| `planned`     | approved, and a milestone of `milestones/*.milestones.org` cites it and is not `:status: completed`  |
| `implemented` | approved, and every milestone citing it is `:status: completed`                                      |

A milestone cites a requirement in the ledger's sense: in its introduction or its
`*** Spec Changes` or `*** Requirements` section (`ah_areq_ledger::milestones`).

**Outstanding** (the selector's requirement count) is `proposed`, `approved` or
`planned`: not yet implemented, and not taken off the path. The tooltip shows the
three separately, because a `proposed` requirement waits on the operator and an
`approved` one on a plan.

What it cannot tell:

- **Past `implemented`.** Reviewed, merged into agents, landed and shipped need
  branch and release-tag reachability; the ledger computes them, the index does
  not. An `implemented` requirement may or may not be shipped.
- **Untagged cards.** Most cards carry no `[status:…]` tag and read as
  `approved`; one that was implemented without a milestone citing it reads as
  outstanding.
- **Cards at other heading levels.** A heading naming a requirement at a level other
  than `###` is not a card under the Derivation rules, so it is not listed; their
  number is reported as `uncarded`, so the gap is visible instead of silent.

### WSIX-REQ7: The counts and listings come from the daemon's in-memory index `[status:proposed]`

The selector and the page read the workspace index endpoints
([REST-Service/API.md → Workspaces](REST-Service/API.md#workspaces)), served
from the daemon's in-memory index of the hosted checkout
([Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](Agentic-Issue-Tracking.md#the-daemons-in-memory-index)),
which is never stale and re-parses only changed files. A workspace whose
checkout the server does not host answers `409`, and the selector shows no
counters for it (WSIX-REQ2).

Observed: `crates/ah-rest-server/tests/workspace_index.rs`
checks the counts and listings over a real checkout, that an unchanged checkout
keeps its revision, that an added and a deleted issue file show at the next
read, and the `409` and `404` answers.

### WSIX-REQ8: The breadcrumb's workspace item shows the selected workspace's counters `[status:approved]`

Origin: operator, 2026-11-24 (verbatim, typos kept), first as a variant:

> I'd like to see a version where the issue counts and the requirements count are
> visibile right in the breadcrumps for the selected workspace. We can also
> move the title before the progress bar circle and the priority setter.

then as the design:

> OK, I see the stories that you are mentioning, but the task details pages
> are still using the old designs. You really need to reduce the proliferation
> of duplicated code and alternative implementations. Let's try to drop the
> black background on the issues and requirements counters in the top bar.

The breadcrumb's workspace item (the first crumb of every shell page,
TDP-REQ2, and the secondary pages' `Navbar`) shows the **current workspace's**
two counters of WSIX-REQ1 between its name and its ▾: the same component,
look, accessible names and tooltips with the breakdown by status, each a link
to its browse page (WSIX-REQ3; it does not open the popup). The counters are
glyph and digits on the bar's background, with no chip fill
([top-bar.md → TOP-60..TOP-63](Design-System/WebUI/top-bar.md#24a-the-workspace-items-counters-and-the-title-first-top-60top-63)).
The workspace's name and its ▾ still open the selector popup, whose rows keep
their own counters. On a workspace's own pages (`/workspaces/:id/issues`,
`/areqs`) the item is that workspace's: its name and counters, though it is not
the selected one. Opening such a page, by a counter link or a pasted URL, never
changes the selected workspace.

- The item asks for the current workspace's counts **when the page shows it**
  (not only when the popup opens: the one exception to WSIX-REQ2's last
  paragraph), again when the current workspace changes, and again when the popup
  opens; the shown counts stay while a refresh loads.
- WSIX-REQ2's states hold in the item: a skeleton of the counters' size while
  loading, **nothing** when the counts cannot be had, and `0` for a known zero.

Observed: `WorkspaceSwitcher-counters.test.tsx` ("the crumb's own counters")
checks the counts asked for at mount without the popup, the links, the name and
▾ opening the popup while a counter does not, the three states, and a new
request after a switch; `task-details-top-bar.test.tsx` checks the counters
and the title-first order on the task page; the Storybook stories
`pages-taskdetails--workspace-counters-*` and `--long-names*` cover the
states.

## Cross-references

- [WebUI-PRD.md → Workspace Navigation](WebUI-PRD.md#workspace-navigation)
- [Issue-Files.md](../ah-lib/specs/Issue-Files.md)
- [Manager-Agent.md → FM-REQ42: The requirement lifecycle](Manager-Agent.md#fm-req42-the-requirement-lifecycle)
- [Task-Details-Review-Sidebar.md → Derivation rules](Task-Details-Review-Sidebar.md#derivation-rules)
- [Workspace-Feed.md](Workspace-Feed.md)
- [REST-Service/API.md → Workspaces](REST-Service/API.md#workspaces)
