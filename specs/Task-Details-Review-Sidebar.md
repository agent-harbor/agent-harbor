---
title: Task Details Review Sidebar
status: Draft
last_updated: 2026-11-18
---

<!-- cspell:ignore assocaited milsetone tabbar -->

# Task Details Review Sidebar

> **Status:** ☐ Proposed; partly implemented. The changes-sidebar extension of 2026-11-18
> (RS-REQ9..RS-REQ14) is planned as `FM16`; the operator's decisions of
> 2026-11-18/19 amend RS-REQ9..RS-REQ13 and add RS-REQ18..RS-REQ20. The record derivation exists
> (`crates/ah-rest-server/src/review_record.rs`). The REST endpoint, the WebUI
> tabs and the TUI view do not exist yet. Milestone:
> [`milestones/Task-Details-Review-Sidebar.milestones.org`](../milestones/Task-Details-Review-Sidebar.milestones.org).
> Fleet plan item: `FM5` in
> [`milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`](../milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org)
> (Review Sidebar part only; Fork-to-Distill stays with `fm-mgr`).

## Summary

A reviewer of agent work needs its parts in a fixed order of importance:
requirements first, then the spec changes with the
wide-blast-radius behavior changes at their top, then the implementation
details, the tests and the code (the tab order of RS-REQ9 as amended on
2026-11-18/19).
This spec splits the Task Details page's review sidebar into those views and
defines the single review record that every surface prints. The sidebar's layout
and the REST route are already defined in
[WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar) and the
`/api/v1/tasks/{id}/review-record` row of its endpoint table. The behavior
requirements come from [Manager-Agent.md](Manager-Agent.md) (`FM-REQ7`,
`FM-REQ10`, `FM-REQ11`, `FM-REQ29`). The `RS-REQ` ids below restate each
requirement as a testable unit and name its parent.

## Requirements

### RS-REQ1: Spec Changes is the first tab and opens first

The Review Sidebar has four tabs in this order: **Spec Changes**, **Tests**,
**Implementation Details**, **Code**. It opens on the first tab that has content.
Parent: `FM-REQ10`, [WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar).
☐ Superseded in part (operator, 2026-11-18): RS-REQ9 adds **AREQs** as the first tab;
since 2026-11-19 the tabs are **Requirements**, **Specs**, **Implementation
Details**, **Tests**, **Code** (RS-REQ9).

### RS-REQ2: requirement changes are pinned at the top of Spec Changes

A block titled **requirement Changes at a Glance** sits at the top of Spec Changes. It
lists every added, modified or removed `<NS>-REQ<n>` card in the task's spec
files, each with its file and change kind. Parent: `FM-REQ29`.
☐ Superseded in part (operator, 2026-11-18): the cards move into the
Requirements tab's "In this scope" block (RS-REQ9).

### RS-REQ3: Wide-blast-radius changes sit directly below the requirement block

The second block lists every changed file that governs agent behavior:
`AGENTS.md` and `CLAUDE.md` at any depth, `.ah/manager/**`, `.ah/autonomy.md`,
and `repro-workspace.toml` (the workspace role definitions). Each file also
appears in its category list, so the record stays complete. Parent: `FM-REQ29`.

### RS-REQ4: Every requirement and wide-blast card offers Undo and Request Changes

Each card has **Undo / Revert**, which reverts that commit without touching a
working-tree index, and **Request Changes**, which sends the operator's note to
the Manager or the worker. Both behaviors come from `FM-REQ7` and `FM-REQ29`.
The server endpoints are defined in the FM5 plan (not this spec).

### RS-REQ5: The Tests tab groups Verification entries by milestone, failing first

Each milestone's `*** Verification` entries appear under that milestone with
name, description, status (passing, failing or pending) and file link. Failing
entries sort first. Parent: [WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar).

### RS-REQ6: Implementation Details shows the milestone text and linked source files

The tab renders each milestone's `*** Implementation Details` as written and
links every `*** Key Source Files` entry. Parent: WebUI-PRD Review Sidebar.

### RS-REQ7: One review record, served without a model call

`GET /api/v1/tasks/{id}/review-record` returns the `ReviewRecord` JSON built
from the session's changed paths and the before/after text of its spec files.
It makes zero LLM calls. `ah session show --review` and `ah review` print the
same record ([CLI/session.md](CLI/session.md), [CLI/review.md](CLI/review.md)),
and the same record feeds the inbox item page and `ah session status --review`.
The route parses the plan at the task's current revision with the shared
milestone parser and joins the session diff for the spec diffs and the Code
tab. Parent: `FM-REQ11`.

### RS-REQ8: The derivation is pure, deterministic and read-only

Path classification, the requirement diff and the grouping are functions of their
inputs. The derivation runs no git command and writes no file. The tabs are
views: nothing is written to the repository to render them. Parent: `FM-REQ29`
("post-hoc review", not pre-approval).

<!-- RS-REQ15..RS-REQ17 moved here unchanged in substance from WebUI-PRD.md §
Review Sidebar on 2026-11-18, when that section became a pointer to this spec. -->

### RS-REQ15: Cards show their origin, their approval state and a Summary ⇄ Diff toggle

Each requirement and wide-blast-radius card carries an origin badge,
`operator-distilled` or `branch-commit`. Each spec card shows its path, its
sections, the summary, its commits and its approval state: pending is amber,
with an **Approve** action while a feedback request for it is open. Every spec
card has a **Summary ⇄ Diff** toggle and the post-hoc **Undo / Revert** and
**Request Changes** of RS-REQ4; **Request Changes** opens an inline feedback
input anchored to the card. Parent: `FM-REQ29`.

### RS-REQ16: Under `require-approval`, distilled updates are staged cards

When a workspace sets `[manager_agent.distillation] approval =
"require-approval"`, distilled updates appear in the same blocks as staged
amber cards with a one-click **Approve & Apply** button beside **Discard** and
**Request Changes**, and nothing is written to the target file until applied.
Under the default `post-hoc-review` they land at once and the cards offer
**Undo / Revert** instead. Parent: `FM-REQ29`.

### RS-REQ17: The scope of a task, with a milestone selector, and a task with no plan

For an `ah implement` task, the tabs cover the milestones of its plan that were
in progress or completed during the task, and a selector narrows them to one
milestone. A task with no plan shows only **Code**, plus **Requirements** and **Specs**
(with their extracted requirement and wide-blast-radius cards) built from the diff's
changed files, without milestone summaries. RS-REQ10 adds the scopes of a
Manager conversation and of a branch session. Parent: `FM-REQ10`.

<a id="the-changes-sidebar"></a>

## The Changes Sidebar: Requirements, Scopes and Actions (decided 2026-11-18 and 2026-11-19)

The operator's words (2026-11-18): "I think the way to do this is to rely on the
new design for the changes sidebar where requirements, spec changes, added tests and
code diffs are displayed in different categories. I'd like the requirements to show up
there as soon as they are proposed in a manager conversation and once I edit and
approve them, they start being tracked in the undelivered inventory that I can
easily examine at all times. [...] When I talk to the root/main manager session,
it doesn't have an assocaited branch, so the changes are grouped by the active
branches that the manager indirectly created. When I look at a session already
working in a specific branch (e.g. a milestone campaign agentic driver or an
implementation agent, I view the changes in the particular branch and I can use
the grouping UI to see them on a milestone per milsetone basis or even as
individual commits). The unapproved requirements are tracked globally in the workspace
if they are in a repo with a latest branch and can be displayed in the sidebar
from any session. They are typically interacted with from the main manager chat
window."

This spec owns the sidebar's categories, scopes and actions on every page that
shows it: the task-details page and the Manager conversation page
([WebUI-PRD.md → Home](WebUI-PRD.md#home-the-conversation-page)), and the TUI's
changes pane ([TUI-PRD.md → Home](TUI-PRD.md#home-the-conversation-layout)). The
requirements it lists come from the requirements ledger
([Manager-Agent.md → The Requirements Ledger](Manager-Agent.md#the-requirements-ledger),
`FM-REQ39`..`FM-REQ44`, `FM-REQ50`). The tabs, the card actions and the
sidebar's layout follow the design the operator agreed with the ux-home session
(operator, 2026-11-19: "Latest design has been almost agreed upon in the
ux-home session"); the sidebar is the same on the home, Manager conversation
and task-details pages.

<a id="rs-req9-requirements-are-a-category-of-their-own-and-come-first"></a>

### RS-REQ9: Requirements are a tab of their own and come first

The sidebar has five tabs, in this order: **Requirements**, **Specs**,
**Implementation Details**, **Tests** (with the tests the changes add marked as
added), **Code** (the session's diff). The tabs are the top level: no Files or
Changes level sits above them. "Requirements" is the tab's name in both UIs
(it was "requirements" until 2026-11-19); Implementation Details stays a tab, before
Tests (ux-home design, agreed with the operator, 2026-11-19). The tab set
replaces RS-REQ1's four tabs and RS-REQ2's pinned requirement block: the requirement cards
move from the top of Specs into the Requirements tab, and Specs keeps the
wide-blast-radius block of RS-REQ3 at its top. The tab bar is one row holding
only the tabs; the filter box sits below it, and the per-milestone / per-commit
grouping is in the filter's advanced panel. The Requirements tab has three
blocks:

1. **Needs your approval**: every `proposed` requirement the ledger tracks globally
   (those on the agentic mainlines and the active branches, FM-REQ41), on
   every page, in whichever session it was proposed. Agent-added requirements awaiting
   post-hoc review (FM-REQ50) follow them, with their own badge.
2. **In this scope**: the requirements added, changed or removed in the page's scope
   (RS-REQ10), with their diff, as RS-REQ2's cards were.
3. **Undelivered**: the undelivered inventory, collapsed by default, with the
   grouping and the fields
   [Manager-Agent.md → FM-REQ44](Manager-Agent.md#fm-req44-the-undelivered-inventory)
   specifies.

Parent: `FM-REQ29`, `FM-REQ39`, `FM-REQ44`, `FM-REQ50`.

☐ Amended (operator, 2026-11-18 and 2026-11-19). Implementation Details stays a
tab (the operator asked what the specs say about it and then listed it among
the tabs). The tab titles are short: "The titles of the sections in the right
sidebar can be shortened to "AReqs, Specs, Implementation Details, Tests,
Code"", and on 2026-11-19 "The AReqs title in the right sidebar should be
renamed to Requirements". The tabs are, in this order: **Requirements**,
**Specs**, **Implementation Details**, **Tests**, **Code** (the order of the
operator's list, which moves Implementation Details before Tests). They are the
sidebar's top level: "I see a weird organization with "Files" and "Changes"
displayed as initial choices and most of what the new specs are describing
nested under changes. Instead, this should be replaced with the organization
described in the specs at the top-level. The current diffs is one of the things
that can be displayed. You need to flesh out the services that will provide the
data for the other categories and build the stand-ins for them". There is no
Files or Changes level above the tabs; the session's current diff is the
**Code** tab. Each tab's data comes from an injected service, and each service
has a parametric Storybook stand-in, so every tab shows realistic content and
works in Storybook ([WebUI-Testing-Architecture.md](WebUI-Testing-Architecture.md#injected-services)
WTA-REQ10, WTA-REQ11). The stand-ins' requirements are as short as real ones,
sampled from the spec repositories (operator, 2026-11-18: "Aren't requirements
typically shorter? You can sample some real requirements from our spec repos for
reference.").

☐ Extended (operator, 2026-11-24): a spec file whose format has a
structure of its own (a feature catalog, a milestones file) opens in the
Specs tab in a specialized renderer, with the source and the diff one switch
away. [Specialized-Spec-Renderers.md](Specialized-Spec-Renderers.md) defines
the detection, the registry, the views and each renderer.

### RS-REQ10: The scope follows the page: branches for the Manager, milestones or commits for a branch

- **The main Manager conversation** (the root Manager session has no branch;
  the operator: "When I talk to the root/main manager session, it doesn't have
  an assocaited branch, so the changes are grouped by the active branches that
  the manager indirectly created"): the changes are grouped by **all the active
  branches the workspace's Manager created**, directly or through any of its
  conversations, sessions and campaigns, one group per branch with its
  repository, the session working on it and its stage (working, waiting for
  review, landing). A branch leaves the list when it lands or is abandoned.
- **Another Manager conversation** (one the Manager started on an event or a
  schedule, or split off a topic): the branches that conversation led to, with
  a one-click switch to all of the Manager's branches (operator, 2026-11-19).
- **A session working in a branch** (a campaign driver, an implementation agent,
  a reviewer): the changes of **that branch**, grouped **per milestone** (the
  default, from the milestones files the branch changes, as RS-REQ5 groups
  tests) or **per commit**. The grouping is chosen in the filter box's advanced
  panel below the tab bar (RS-REQ19), not by a dropdown in the tab bar
  (operator, 2026-11-18: "The "Per milestones/commit" dropdown should not
  appear in the tabbar of the right sidebar as it prevents the tab bar for
  spanning the full width."). Every tab follows the grouping.
- **Every page**: the Requirements tab's "Needs your approval" block is global
  (RS-REQ9), so a proposal is approvable from any session; it is typically
  handled from the main Manager conversation.

The scope is computed from the session registry, the branches' commits and the
milestones files, with no LLM call (`FM-REQ11`).

<a id="rs-req11-reword-in-place-approve-with-one-click"></a>

### RS-REQ11: Edit in place, approve with one click, comment to the Manager

☐ Amended (operator, 2026-11-18): "requirements don't need a "Reword" button IMO. They
can just be inline editable." A proposed requirement card has no Reword button: its
text is edited inline (clicking into it edits it in place), saved on blur or
Ctrl/⌘+Enter, and Escape reverts (default; operator may revise). **Approve** is
one click; **Reject** takes an optional reason; **Comment** sends
`Regarding "<selection>": <comment>` to the Manager conversation the requirement came
from (ux-home design, agreed with the operator, 2026-11-19). `[status:proposed]` A comment may be spoken: with the review sidebar open, the composer's voice input anchors each spoken item to the sidebar item, file, line range or hunk the user was looking at ([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), "Voice input and the read-back"; [Eye Tracking](Eye-Tracking.md)), and on OK each is sent as a Comment with that anchor as its selection. (Approved 2026-11-21 by
Zahary Karadjov.) Approve records the approval at once,
puts the requirement in the undelivered inventory and writes its spec edit as edited;
the effects, and how the edit lands, are specified in
[Manager-Agent.md → Approving, rewording and rejecting](Manager-Agent.md#approving-rewording-and-rejecting).
Approve, Reject and the inline edit are UI actions
([UI-Actions-On-Session-Files.md](UI-Actions-On-Session-Files.md), 2026-11-25):
applied by the executor of the session that holds the card, with the card as the
operator read it as the expected value; a conflict or an unreachable session is
shown on the card, and nothing is queued.
A card already approved keeps RS-REQ4's **Undo / Revert** and **Request
Changes**; an agent-added card also offers Approve, which confirms it
(FM-REQ50). The card shows the conversation the requirement came from and links to
it. Parent: `FM-REQ29`, `FM-REQ43`, `FM-REQ50`.

Operator decision (2026-11-21, Q6): "requirement editing in the TUI is inline, like
the WebUI (RS-REQ11): no Reword dialog/key. Enter (or the edit key) on a requirement card turns it into an editable text area in place; save/cancel keys as
the TUI's other inline editors use. Selecting a range and commenting sends the
comment to the Manager as the WebUI does, if the TUI has text selection in
that widget." In the TUI's changes pane, `keys:edit-areq` (Enter on the
selected proposed card) turns the card's text into an editable text area in
place, saved and cancelled with the keys of the Task Entry text area, and
Comment sends `Regarding "<selection>": <comment>` to the requirement's Manager
conversation. The TUI changes pane is not built yet (2026-11-21), so this
applies when it lands.

<a id="rs-req12-feedback-requests-the-operator-must-act-on-are-in-the-sidebar"></a>

<a id="rs-req12-feedback-requests-are-not-in-the-sidebar"></a>

### RS-REQ12: Feedback requests are Questions in the centre column, not in the sidebar

☐ Amended (operator, 2026-11-18), replacing the "Needs you" strip this
requirement placed above the categories: "The feedback requests should not
appear in the sidebar. They are typically rendered in the central column when I
switch between the inbox items." Neither sidebar lists feedback requests or
approval requests (ux-home design, agreed with the operator, 2026-11-19). The
open feedback requests and approval requests of the page's scope (for the main
Manager conversation, those of every session the Manager started, as RS-REQ10
scopes its branches) are **Questions** rows at the top of the central column
([WebUI-Task-Details-Page.md → TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)),
each opening its question card, and the inbox's navigation (Next in inbox,
Alt+[ back) reaches them. Their single source is the persisted per-session wait
state that feeds the inbox
([Inbox-Prioritization.md → Inbox Items](Inbox-Prioritization.md#inbox-items)),
never a list of its own; that state is Inbox-Prioritization `M16`
(`session_wait_state`, in flight on another branch, not yet on `agents`).
Proposed requirements stay in the Requirements tab's "Needs your approval" block
(RS-REQ9). Parent: `FM-REQ9`, `FM-REQ12`.

### RS-REQ13: The sidebar opens on what needs the operator

The sidebar is managed by the system: it opens on the Requirements tab when its
approval block has content, else on the scope's first tab with changes, and
moves to a new item that needs the operator only when the operator is not
typing in it. Items stay until acted on (level-triggered, `FM-REQ40`). Parent:
`FM-REQ10`.

### RS-REQ14: The same record on every surface

The Requirements tab and the scope groups are served by the review record's
REST route and the ledger's (`GET /api/v1/areqs`, and
`GET /api/v1/manager/changes`, the Manager's active branches, with an optional
`?conversation=<id>` filter for a non-main conversation's default scope), and
the TUI's changes pane prints the same record (RS-REQ7). Parent: `FM-REQ11`.

### RS-REQ18: A comment on a selection goes to the Manager as `Regarding "quote"`

☐ Proposed (operator, 2026-11-18). The operator: "Ideally, I should also be
able to select a range and provide a comment which is then sent to the manager
agent."; asked "What's the purpose of the "conversation" button in requirement
cards?", and then: "I think the conversation button can be renamed to
"comment" and it can forward the active selection as I have suggested with
something like Regarding "quote": <comment>."

- The requirement card's former **conversation** button is **Comment**. It opens an
  input anchored to the card. On submit, the Manager conversation the requirement came
  from (the main Manager conversation when it has none) receives the message
  `Regarding "<quote>": <comment>`, where `<quote>` is the text selected in the
  card when Comment was pressed, or the requirement's id when nothing is selected
  (default; operator may revise).
- Selecting a range of text anywhere in the sidebar's cards offers Comment for
  that selection, with the same message.
- The card still links to the conversation the requirement came from (RS-REQ11).
- _Observed by:_ a component test that a selection plus a comment sends exactly
  `Regarding "<selection>": <comment>` to the conversation service; a story
  whose stand-in records it.

### RS-REQ19: The tab bar fits one row, and the filter box sits below it

☐ Proposed (operator, 2026-11-18 and 2026-11-19). The operator: "I guess we
can offer something like the advanced filter queries and expandable dialog that
we have in the left sidebar. Placing the filter controls at the top will also
make the two sidebars visually consistent."; and on 2026-11-19: "The default
width of this sidebar should create an even split between the central column
and the right sidebar. This would allow the tab bar to be displayed on a single
row by default. The filter box should appear below the tab bar as filters might
be section-specific. The height of the tab and its surrounding space should be
set in a way such that the filter boxes in both sidebars end up aligned
vertically."

- **Default width.** Until the operator resizes it, the right sidebar takes
  half of the width the central column and the right sidebar share.
- **One-row tab bar.** At that width the five tabs fit on one row; the tab bar
  holds the tabs only (no grouping dropdown or other control).
- **The filter box** is directly below the tab bar. It is the changes filter of
  [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md#filter-language-shortcuts)
  (the filter language with its sigils, `?` menu and advanced panel, which also
  holds the per-milestone or per-commit grouping). Its terms may be specific to
  the tab shown. Its placeholder names the tab and ends with "Type ? for help"
  (for example "Filter requirements… Type ? for help").
- **Aligned with the left sidebar.** The tab bar's height and spacing put the
  top edge of this filter box at the same y as the left sidebar's filter box
  ([WebUI-PRD.md → WHOME-REQ9](WebUI-PRD.md#whome-req9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)).
- _Observed by:_ a Playwright test at 1280 and 1920 px: the sidebar's default
  width equals the central column's within 1 px, the tabs' bounding boxes share
  one row, and the two filter boxes' top edges are equal.

### RS-REQ20: Code is the task-details page's diff viewer

☐ Proposed (operator, 2026-11-18). The operator: "The home page currently seems
to re-invent the diff viewer and other elements of the sidebar which are
already defined in the task details page."; "last time I was working on the
TaskDetails page, there was a story that was showing the sidebar with beautiful
diff rendering. Now this story is gone [...]. These are regressions in my
book."; "Why isn't there a story task details page with a proper diff rendering
as we had in the past."

- The **Code** tab is the task-details page's interactive diff viewer
  ([WebUI-PRD.md → Task Details Page](WebUI-PRD.md#task-details-page), Right
  Column) on every page that shows the sidebar; no second diff viewer exists.
- Storybook has a story of the task-details page with the sidebar open on Code,
  showing a multi-file diff with syntax highlighting, word diff and line
  numbers, served by the stand-in.
- _Observed by:_ the WTA-REQ6 check (no component of its own in the home
  page's sidebar) and that story's render test.

## Design

### Data model

`ReviewRecord` (`crates/ah-rest-server/src/review_record.rs`) holds:

- `areq_changes`: `{id, path, change: added|modified|removed}`, ordered by path,
  then id.
- `wide_blast_radius`: changed files that match the behavior-file rules.
- `spec_files`, `test_files`, `implementation_files`, `other_files`: every
  changed file, by category, path-ordered.

### Derivation rules

- **Category** is decided by path alone, in this order: a Markdown or Org file
  under a `specs` or `milestones` directory is a spec. A file under a `tests`,
  `test`, `__tests__` or `e2e-tests` directory, or whose name contains `_test.`,
  `.test.` or `.spec.`, is a test. A file in a known source language is an
  implementation. Anything else is other.
- **requirement cards** are `### <NS>-REQ<n>` headings. A card runs to the next heading
  of any level. The diff compares card bodies between the before and after text
  of each spec file. Prose outside a card never produces a requirement change.
- **Renames** become a deletion of the old path and an addition of the new one.
- **Malformed** `--name-status` lines are an error, never silently dropped.

### Staged updates

A staged update (RS-REQ16) records the blob of the target file it was made
against. **Approve & Apply** writes it only while the target still has that
blob. If the file has changed since, nothing is written: the card says so, and
the update is distilled again against the current text and staged for a new
approval.

### Milestone parsing

The Tests and Implementation Details tabs read the milestone files through the
shared milestone parser (`crates/ah-rest-server/src/milestone_parser.rs`). The
Requirements and Specs tabs read the record. Wiring the parser into `ReviewRecord` is
RS2 in the milestone.

### Reopen Milestone

Reopening a completed milestone sets its `:status:` to `in_progress`, a value
of the status vocabulary of
[Milestones-Files.md](../ah-lib/specs/Milestones-Files.md), written as
`ah milestone` writes a status, so the file still passes `ah lint`. In a
split layout the root or index row of the milestone changes with its detail
page. The operator's feedback goes to the plan's campaign (`@<plan-slug>`).
Its `*** Verification` entries return to `status: pending`. Milestones admitted
on its completion (those whose `:depends_on:` or `:external_prereqs:` name it
and that have started) keep running; the reopen notice names them to their
campaigns.
☐ Not implemented: FM5 in
[the Fleet and Campaign Manager plan](../milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).

## Divergences recorded for the operator

1. The FM5 plan cites `specs/Milestones-Execution.md` §"Milestone Review Record".
   No such section exists on `origin/agents`. This spec is the place that defines
   it, until a reviewer asks for it to move.
2. The FM5 plan says the sidebar has three tabs. WebUI-PRD defines four, adding
   **Code**. This spec follows WebUI-PRD.
3. `milestones/Session-Viewer-UI-Extensions-Followups.milestones.org` uses
   "FM1–FM5" for a different campaign (Session Viewer UI Extensions). Its FM5 is
   not the Fleet FM5. Cross-references between the two must name the file.
4. The FM5 plan's Verification item for the Fork-to-Distill routing belongs to
   `fm-mgr`. It is out of scope here.
