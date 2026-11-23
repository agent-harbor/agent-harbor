---
title: Workspace Index (issues and AREQs per workspace)
status: Draft, Needs-Implementation
last_updated: 2026-11-23
---

<!-- cspell:words uncarded -->

# Workspace Index

## Summary

The operator, 2026-11-23 (verbatim):

> In the workspace selector popup, there should be counters showing the number
> of issues per workspace and the number of outstanding/unimplemented AReqs. If I
> click these counters, I should be taken to a page where I can browse them.

This document specifies those counters, the browse page they lead to, the rules
that decide what is counted, and the REST endpoints that serve them. The index is
a **read-only view of the workspace's checkout**: the issue files under
`issues/` ([Issue-Files.md](../ah-lib/specs/Issue-Files.md)), the AREQ cards in
`specs/**/*.md`, and the milestones files that plan them. It adds no record store
and no reporting obligation, for the same reason the
[Workspace Feed](Workspace-Feed.md) and the
[AREQ ledger](Manager-Agent.md#fm-areq40-the-ledger-is-level-triggered) add none:
the files are the source of truth, and recomputing from them gives the same answer
as keeping an index up to date.

**Relation to its neighbors.**

- The [Workspace Feed](Workspace-Feed.md) reports **changes** (an issue file
  appearing or disappearing in a commit). The index reports **the current
  state** of the same files. The two agree on what an issue is: one file under
  `issues/`, open while it exists (Issue-Files.md § "Closure Is Deletion").
- The [AREQ ledger](Manager-Agent.md#fm-areq42-the-areq-lifecycle) computes every
  AREQ's full lifecycle across branches and release tags. The index computes the
  part of that lifecycle one checkout can answer (WSIX-AREQ6) and uses the
  ledger's stage names for it, so a number in the selector never contradicts the
  ledger's own.

## Implementation Status

| Surface                                                 | Status                                                                                          |
| ------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| Counters in the workspace selector (WSIX-AREQ1, 2)      | ☐ implemented in the WebUI against the client contract, with stand-in data in Storybook         |
| Browse page `/workspaces/:id/issues` and `/areqs` (3–4) | ☐ implemented in the WebUI against the client contract, with stand-in data in Storybook         |
| Issue status rule (WSIX-AREQ5)                          | ☐ implemented by the stand-in generator `webui/app/scripts/generate-workspace-index-fixture.ts` |
| AREQ status rule (WSIX-AREQ6)                           | ☐ implemented by the stand-in generator; the REST server does not compute it yet                |
| REST endpoints (WSIX-AREQ7)                             | **NOT IMPLEMENTED**: the client and its types exist; `ah-rest-server` has no route              |

## Requirements

### WSIX-AREQ1: Each workspace in the selector popup shows its issue count and its outstanding-AREQ count `[status:proposed]`

Origin: operator, 2026-11-23 (the words quoted in § Summary).

Every row of the workspace selector popup (the dropdown of
[WebUI-PRD.md → Workspace Navigation](WebUI-PRD.md#workspace-navigation), the first
breadcrumb item of every page, TDP-AREQ2) shows two counters after the
workspace's name:

- **issues**: the workspace's live issues (WSIX-AREQ5), with an issue glyph;
- **AREQs**: its outstanding AREQs (WSIX-AREQ6), with a requirement glyph.

Each counter is a link with an accessible name that says what it counts
(`809 live issues`, `423 outstanding AREQs`) and a tooltip that breaks the number
down by status. The counters use the shared design tokens (`text-muted`,
`bg-surface-hover`, `border-bdr-subtle`) and are legible in both themes.

Observed (☐ not yet): in the selector story with counters, each row shows both
counters, and a screen reader names them as above.

### WSIX-AREQ2: A count that is not known is not shown `[status:proposed]`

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

### WSIX-AREQ3: Clicking a counter opens the browse page on the matching tab and closes the popup `[status:proposed]`

Clicking the issues counter goes to `/workspaces/:id/issues`, and the AREQs
counter to `/workspaces/:id/areqs`, where `:id` is the workspace's identity
(`ws_<ULID>`). The popup closes. Clicking a counter does **not** switch the
current workspace; clicking elsewhere in the row still does. The counters are
ordinary links, so a middle click opens the page in a new tab.

Observed (☐ not yet): a vitest clicks the AREQs counter of a non-current
workspace and sees the link's target, the popup closed and no `onSwitch` call.

### WSIX-AREQ4: The browse page lists, filters, sorts and shows one item in detail `[status:proposed]`

`/workspaces/:id/issues` and `/workspaces/:id/areqs` are one page with two tabs,
in the standard page shell: the page top bar (hamburger menu, the workspace
selector as the first crumb, the page title, search) and the page status bar with
the inbox, as on the home page. It has:

- **a list** of the tab's items, each row with its status, title and the fields
  below;
- **a search box** that filters by substring over the id or file name, the
  title and the area or spec path;
- **a status filter** whose options are the statuses present in the list, with
  their counts; the AREQ tab opens filtered to the outstanding statuses, the
  issue tab to the live ones;
- **a sort**: issues by recorded date (newest first, the default), title or
  status; AREQs by id (the default), spec file or status;
- **a detail pane** for the selected item: an issue's org text rendered
  (headings, drawers as a property table, source blocks as code, links), with its
  path; an AREQ's card text, its spec file and line, the spec section around it,
  the milestones that plan it and its evidence (WSIX-AREQ6);
- **keyboard navigation**: `j`/`k` and the arrow keys move the selection, `/`
  focuses the search, `Escape` clears it, `[` and `]` switch tabs;
- **both themes**, through the shared tokens only.

The selected item is in the URL (`?item=<name or id>`), so a link to one issue or
one AREQ can be shared. Issue rows show status, title, area and recorded date;
AREQ rows show status, id, title and spec file.

Observed (☐ not yet): the browse page stories render each tab in both themes;
unit tests filter, sort and move the selection with the keyboard.

### WSIX-AREQ5: The issue status rule `[status:proposed]`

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

### WSIX-AREQ6: The AREQ status rule `[status:proposed]`

An AREQ is a **card**: a `### <NS>-AREQ<n>` heading in a Markdown file under
`specs/` of the workspace's checkout, running to the next heading of any level
([Task-Details-Review-Sidebar.md → Derivation rules](Task-Details-Review-Sidebar.md#derivation-rules),
the rule the ledger uses). An id written as a card twice keeps its first card in
path order.

Its status is the AREQ ledger's stage (FM-AREQ42), computed from the checkout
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

A milestone cites an AREQ in the ledger's sense: in its introduction or its
`*** Spec Changes` or `*** Requirements` section (`ah_areq_ledger::milestones`).

**Outstanding** (the selector's AREQ count) is `proposed`, `approved` or
`planned`: not yet implemented, and not taken off the path. The tooltip shows the
three separately, because a `proposed` AREQ waits on the operator and an
`approved` one on a plan.

**Evidence** is shown with every AREQ but never changes its status: the files of
the checkout at `HEAD` outside `specs/`, `milestones/`, `issues/` and `docs/` that
cite the id (`git grep`), each classified as `test` or `implementation` by the
Derivation rules' path rule. An outstanding AREQ with evidence is counted in
`citedOutstanding`, and the page marks it, so the operator can see which
"outstanding" AREQs code already claims to serve.

What it cannot tell, stated on the page:

- **Past `implemented`.** Reviewed, merged into agents, landed and shipped need
  branch and release-tag reachability; the ledger computes them, the index does
  not. An `implemented` AREQ may or may not be shipped.
- **Untagged cards.** Most cards carry no `[status:…]` tag and read as
  `approved`; one that was implemented without a milestone citing it reads as
  outstanding. Its evidence is the only hint.
- **Cards at other heading levels.** A heading naming an AREQ at a level other
  than `###` is not a card under the Derivation rules, so it is not listed; their
  number is reported as `uncarded`, so the gap is visible instead of silent.
- **Evidence is a citation, not a test result.** A test naming an id may test
  something else, and may be failing.

### WSIX-AREQ7: The endpoints read the checkout, bounded and cached `[status:proposed]`

The endpoints of § REST API serve a workspace whose checkout the server hosts,
resolved exactly as the template apply resolves it
([API.md → Workspaces](REST-Service/API.md#workspaces): a single-user server's
`workspace_root` whose `.ah-workspace` identity is `{id}`; a hosted workspace's
executor inspects its own checkout, as `TaskMilestones` does). Any other workspace
answers `409` with the reason, and the selector shows no counters for it
(WSIX-AREQ2).

The index is computed once per **fingerprint**: the checkout's `HEAD` commit and
the newest modification time and entry count of `issues/`, `specs/` and
`milestones/`. A request whose fingerprint matches the cached one is answered from
the cache; a stale one recomputes once while concurrent requests wait for it
(single flight). Bounds: at most 5,000 issue files and 5,000 spec files, each read
up to 1 MiB; the evidence `git grep` runs once per `HEAD` with a 10 s limit (when it
hits the limit, `evidenceComplete` is `false`); a detail's text is capped at
256 KiB and its spec section at 400 lines, with `truncated` set. Nothing a request
does grows with the number of requests.

Observed (☐ not yet): Rust tests over a fixture checkout check the counts, a
cache hit with no file read on an unchanged fingerprint, a recompute after an
issue file is added, and `409` for a workspace the server does not host.

## REST API

The numbers in the examples are this repository's own at `41da0b6356`, as the
stand-in generator computes them: 453 cards, of which 423 are outstanding and
245 of those already cited by code or tests; 126 AREQ headings are not cards.

All under `/api/v1/workspaces/{id}`, for any member of the workspace's team;
another team's workspace is `404`; a workspace whose checkout the server does not
host is `409` (WSIX-AREQ7). Every response carries the index's `revision` (the
fingerprint's digest) and `computedAt`.

### `GET /api/v1/workspaces/{id}/index` → `WorkspaceIndexSummary`

```text
{
  "workspaceId": "ws_01J...",
  "revision": "3f2a...",
  "computedAt": "2026-11-23T10:00:00Z",
  "issues": {
    "live": 809,                         // filed + provisional + open + in_progress
    "total": 1002,                       // every .org file listed
    "byStatus": { "filed": 13, "provisional": 2, "open": 780, "in_progress": 14, "nonconforming": 193 },
    "legacyMarkdown": 13
  },
  "areqs": {
    "outstanding": 423,                  // proposed + approved + planned
    "total": 453,
    "byStatus": { "proposed": 74, "approved": 230, "planned": 119, "implemented": 30, "rejected": 0, "superseded": 0, "withdrawn": 0 },
    "citedOutstanding": 245,             // outstanding with evidence
    "uncarded": 126,                     // AREQ headings at another level
    "evidenceComplete": true
  }
}
```

### `GET /api/v1/workspaces/{id}/issues` → `WorkspaceIssueList`

`{ revision, computedAt, items: [WorkspaceIssue], truncated }`, every issue,
newest recorded first. `WorkspaceIssue` is
`{ name, path, title, status, statusText, area, recorded, observedIn }`: `name` is
the file stem, `statusText` the `:status:` property as written, `area`,
`recorded` and `observedIn` the drawer's values or `null`.

### `GET /api/v1/workspaces/{id}/issues/{name}` → `WorkspaceIssueDetail`

A `WorkspaceIssue` plus `text` (the file's org source) and `truncated`. The client
renders the org text; the server sends no HTML. `404` when no such file exists.

### `GET /api/v1/workspaces/{id}/areqs` → `WorkspaceAreqList`

`{ revision, computedAt, items: [WorkspaceAreq], truncated, evidenceComplete }`,
every card, in id order. `WorkspaceAreq` is
`{ id, namespace, number, title, specPath, line, status, statusTag, outstanding, milestones: [{ file, id, title, status }], evidence: [{ path, kind }] }`,
where `statusTag` is the heading's tag as written or `null`, and `kind` is `test`
or `implementation`. This list is the checkout's; the ledger's
`GET /api/v1/areqs` stays the cross-branch view.

### `GET /api/v1/workspaces/{id}/areqs/{areqId}` → `WorkspaceAreqDetail`

A `WorkspaceAreq` plus `text` (the card body, Markdown, without its heading) and
`section`: `{ heading, startLine, text, truncated }`, the enclosing `##` section
of the spec file (the nearest heading above the card at a level above `###`),
whole up to the bound. `404` when no card has that id.

## Cross-references

- [WebUI-PRD.md → Workspace Navigation](WebUI-PRD.md#workspace-navigation)
- [Issue-Files.md](../ah-lib/specs/Issue-Files.md)
- [Manager-Agent.md → FM-AREQ42: The AREQ lifecycle](Manager-Agent.md#fm-areq42-the-areq-lifecycle)
- [Task-Details-Review-Sidebar.md → Derivation rules](Task-Details-Review-Sidebar.md#derivation-rules)
- [Workspace-Feed.md](Workspace-Feed.md)
- [REST-Service/API.md → Workspaces](REST-Service/API.md#workspaces)
