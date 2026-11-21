---
title: Task Details Review Sidebar
status: Draft
last_updated: 2026-11-18
---

<!-- cspell:ignore assocaited milsetone -->

# Task Details Review Sidebar

> **Status:** ☐ Proposed; partly implemented. The changes-sidebar extension of 2026-11-18
> (RS-AREQ9..RS-AREQ14) is planned as `FM16`. The record derivation exists
> (`crates/ah-rest-server/src/review_record.rs`). The REST endpoint, the WebUI
> tabs and the TUI view do not exist yet. Milestone:
> [`milestones/Task-Details-Review-Sidebar.milestones.org`](../milestones/Task-Details-Review-Sidebar.milestones.org).
> Fleet plan item: `FM5` in
> [`milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`](../milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org)
> (Review Sidebar part only; Fork-to-Distill stays with `fm-mgr`).

## Summary

A reviewer of agent work needs its parts in a fixed order of importance:
authoritative requirements and wide-blast-radius behavior changes first,
general spec changes next, then the tests, the implementation and the code.
This spec splits the Task Details page's review sidebar into those views and
defines the single review record that every surface prints. The sidebar's layout
and the REST route are already defined in
[WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar) and the
`/api/v1/tasks/{id}/review-record` row of its endpoint table. The behavior
requirements come from [Manager-Agent.md](Manager-Agent.md) (`FM-AREQ7`,
`FM-AREQ10`, `FM-AREQ11`, `FM-AREQ29`). The `RS-AREQ` ids below restate each
requirement as a testable unit and name its parent.

## Requirements

### RS-AREQ1: Spec Changes is the first tab and opens first

The Review Sidebar has four tabs in this order: **Spec Changes**, **Tests**,
**Implementation Details**, **Code**. It opens on the first tab that has content.
Parent: `FM-AREQ10`, [WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar).
☐ Superseded in part (operator, 2026-11-18): RS-AREQ9 adds **AREQs** as the first tab.

### RS-AREQ2: AREQ changes are pinned at the top of Spec Changes

A block titled **AREQ Changes at a Glance** sits at the top of Spec Changes. It
lists every added, modified or removed `<NS>-AREQ<n>` card in the task's spec
files, each with its file and change kind. Parent: `FM-AREQ29`.
☐ Superseded in part (operator, 2026-11-18): the cards move into the AREQs tab's
"In this scope" block (RS-AREQ9).

### RS-AREQ3: Wide-blast-radius changes sit directly below the AREQ block

The second block lists every changed file that governs agent behavior:
`AGENTS.md` and `CLAUDE.md` at any depth, `.ah/manager/**`, `.ah/autonomy.md`,
and `repro-workspace.toml` (the workspace role definitions). Each file also
appears in its category list, so the record stays complete. Parent: `FM-AREQ29`.

### RS-AREQ4: Every AREQ and wide-blast card offers Undo and Request Changes

Each card has **Undo / Revert**, which reverts that commit without touching a
working-tree index, and **Request Changes**, which sends the operator's note to
the Manager or the worker. Both behaviors come from `FM-AREQ7` and `FM-AREQ29`.
The server endpoints are defined in the FM5 plan (not this spec).

### RS-AREQ5: The Tests tab groups Verification entries by milestone, failing first

Each milestone's `*** Verification` entries appear under that milestone with
name, description, status (passing, failing or pending) and file link. Failing
entries sort first. Parent: [WebUI-PRD.md → Review Sidebar](WebUI-PRD.md#review-sidebar).

### RS-AREQ6: Implementation Details shows the milestone text and linked source files

The tab renders each milestone's `*** Implementation Details` as written and
links every `*** Key Source Files` entry. Parent: WebUI-PRD Review Sidebar.

### RS-AREQ7: One review record, served without a model call

`GET /api/v1/tasks/{id}/review-record` returns the `ReviewRecord` JSON built
from the session's changed paths and the before/after text of its spec files.
It makes zero LLM calls. `ah session show --review` and `ah review` print the
same record ([CLI/session.md](CLI/session.md), [CLI/review.md](CLI/review.md)),
and the same record feeds the inbox item page and `ah session status --review`.
The route parses the plan at the task's current revision with the shared
milestone parser and joins the session diff for the spec diffs and the Code
tab. Parent: `FM-AREQ11`.

### RS-AREQ8: The derivation is pure, deterministic and read-only

Path classification, the AREQ diff and the grouping are functions of their
inputs. The derivation runs no git command and writes no file. The tabs are
views: nothing is written to the repository to render them. Parent: `FM-AREQ29`
("post-hoc review", not pre-approval).

<!-- RS-AREQ15..RS-AREQ17 moved here unchanged in substance from WebUI-PRD.md §
Review Sidebar on 2026-11-18, when that section became a pointer to this spec. -->

### RS-AREQ15: Cards show their origin, their approval state and a Summary ⇄ Diff toggle

Each AREQ and wide-blast-radius card carries an origin badge,
`operator-distilled` or `branch-commit`. Each spec card shows its path, its
sections, the summary, its commits and its approval state: pending is amber,
with an **Approve** action while a feedback request for it is open. Every spec
card has a **Summary ⇄ Diff** toggle and the post-hoc **Undo / Revert** and
**Request Changes** of RS-AREQ4; **Request Changes** opens an inline feedback
input anchored to the card. Parent: `FM-AREQ29`.

### RS-AREQ16: Under `require-approval`, distilled updates are staged cards

When a workspace sets `[manager_agent.distillation] approval =
"require-approval"`, distilled updates appear in the same blocks as staged
amber cards with a one-click **Approve & Apply** button beside **Discard** and
**Request Changes**, and nothing is written to the target file until applied.
Under the default `post-hoc-review` they land at once and the cards offer
**Undo / Revert** instead. Parent: `FM-AREQ29`.

### RS-AREQ17: The scope of a task, with a milestone selector, and a task with no plan

For an `ah implement` task, the tabs cover the milestones of its plan that were
in progress or completed during the task, and a selector narrows them to one
milestone. A task with no plan shows only **Code**, plus **Spec Changes**
(with its extracted AREQ and wide-blast-radius cards) built from the diff's
changed files, without milestone summaries. RS-AREQ10 adds the scopes of a
Manager conversation and of a branch session. Parent: `FM-AREQ10`.

<a id="the-changes-sidebar"></a>

## The Changes Sidebar: Requirements, Scopes and Actions (decided 2026-11-18 and 2026-11-19)

The operator's words (2026-11-18): "I think the way to do this is to rely on the
new design for the changes sidebar where AREQs, spec changes, added tests and
code diffs are displayed in different categories. I'd like the AREQs to show up
there as soon as they are proposed in a manager conversation and once I edit and
approve them, they start being tracked in the undelivered inventory that I can
easily examine at all times. [...] When I talk to the root/main manager session,
it doesn't have an assocaited branch, so the changes are grouped by the active
branches that the manager indirectly created. When I look at a session already
working in a specific branch (e.g. a milestone campaign agentic driver or an
implementation agent, I view the changes in the particular branch and I can use
the grouping UI to see them on a milestone per milsetone basis or even as
individual commits). The unapproved AREQs are tracked globally in the workspace
if they are in a repo with a latest branch and can be displayed in the sidebar
from any session. They are typically interacted with from the main manager chat
window."

This spec owns the sidebar's categories, scopes and actions on every page that
shows it: the task-details page and the Manager conversation page
([WebUI-PRD.md → Home](WebUI-PRD.md#home-the-conversation-page)), and the TUI's
changes pane ([TUI-PRD.md → Home](TUI-PRD.md#home-the-conversation-layout)). The
AREQs it lists come from the AREQ ledger
([Manager-Agent.md → The AREQ Ledger](Manager-Agent.md#the-areq-ledger),
`FM-AREQ39`..`FM-AREQ44`, `FM-AREQ50`). The tabs, the card actions and the
sidebar's layout follow the design the operator agreed with the ux-home session
(operator, 2026-11-19: "Latest design has been almost agreed upon in the
ux-home session"); the sidebar is the same on the home, Manager conversation
and task-details pages.

<a id="rs-areq9-areqs-are-a-category-of-their-own-and-come-first"></a>

### RS-AREQ9: Requirements are a tab of their own and come first

The sidebar has five tabs, in this order: **Requirements**, **Specs**,
**Implementation Details**, **Tests** (with the tests the changes add marked as
added), **Code** (the session's diff). The tabs are the top level: no Files or
Changes level sits above them. "Requirements" is the tab's name in both UIs
(it was "AREQs" until 2026-11-19); Implementation Details stays a tab, before
Tests (ux-home design, agreed with the operator, 2026-11-19). The tab set
replaces RS-AREQ1's four tabs and RS-AREQ2's pinned AREQ block: the AREQ cards
move from the top of Specs into the Requirements tab, and Specs keeps the
wide-blast-radius block of RS-AREQ3 at its top. The tab bar is one row holding
only the tabs; the filter box sits below it, and the per-milestone / per-commit
grouping is in the filter's advanced panel. The Requirements tab has three
blocks:

1. **Needs your approval**: every `proposed` AREQ the ledger tracks globally
   (those on the agentic mainlines and the active branches, FM-AREQ41), on
   every page, in whichever session it was proposed. Agent-added AREQs awaiting
   post-hoc review (FM-AREQ50) follow them, with their own badge.
2. **In this scope**: the AREQs added, changed or removed in the page's scope
   (RS-AREQ10), with their diff, as RS-AREQ2's cards were.
3. **Undelivered**: the undelivered inventory, collapsed by default, with the
   grouping and the fields
   [Manager-Agent.md → FM-AREQ44](Manager-Agent.md#fm-areq44-the-undelivered-inventory)
   specifies.

Parent: `FM-AREQ29`, `FM-AREQ39`, `FM-AREQ44`, `FM-AREQ50`.

### RS-AREQ10: The scope follows the page: branches for the Manager, milestones or commits for a branch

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
  default, from the milestones files the branch changes, as RS-AREQ5 groups
  tests) or **per commit**, chosen in the filter's advanced panel. Every tab
  follows the grouping.
- **Every page**: the Requirements tab's "Needs your approval" block is global
  (RS-AREQ9), so a proposal is approvable from any session; it is typically
  handled from the main Manager conversation.

The scope is computed from the session registry, the branches' commits and the
milestones files, with no LLM call (`FM-AREQ11`).

<a id="rs-areq11-reword-in-place-approve-with-one-click"></a>

### RS-AREQ11: Edit in place, approve with one click, comment to the Manager

A proposed AREQ card has no Reword button: its text is edited inline, saved on
blur or Ctrl/⌘+Enter, and Escape reverts. **Approve** is one click; **Reject**
takes an optional reason; **Comment** sends `Regarding "<selection>":
<comment>` to the Manager conversation the AREQ came from (ux-home design,
agreed with the operator, 2026-11-19). `[status:proposed]` A comment may be spoken: with the review sidebar open, the composer's voice input anchors each spoken item to the sidebar item, file, line range or hunk the user was looking at ([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), "Voice input and the read-back"; [Eye Tracking](Eye-Tracking.md)), and on OK each is sent as a Comment with that anchor as its selection. (Approved 2026-11-21 by
Zahary Karadjov.) Approve records the approval at once,
puts the AREQ in the undelivered inventory and writes its spec edit as edited;
the effects, and how the edit lands, are specified in
[Manager-Agent.md → Approving, rewording and rejecting](Manager-Agent.md#approving-rewording-and-rejecting).
A card already approved keeps RS-AREQ4's **Undo / Revert** and **Request
Changes**; an agent-added card also offers Approve, which confirms it
(FM-AREQ50). The card shows the conversation the AREQ came from and links to
it. Parent: `FM-AREQ29`, `FM-AREQ43`, `FM-AREQ50`.

<a id="rs-areq12-feedback-requests-the-operator-must-act-on-are-in-the-sidebar"></a>

### RS-AREQ12: Feedback requests are Questions in the centre column, not in the sidebar

Neither sidebar lists feedback requests (ux-home design, agreed with the
operator, 2026-11-19). The open feedback requests and approval requests of the
page's scope (for the main Manager conversation, those of every session the
Manager started, as RS-AREQ10 scopes its branches) are **Questions** rows at the
top of the central column, each opening its question card. Their single source
is the persisted per-session wait state that feeds the inbox
([Inbox-Prioritization.md → Inbox Items](Inbox-Prioritization.md#inbox-items)),
never a list of its own; that state is Inbox-Prioritization `M16`
(`session_wait_state`, in flight on another branch, not yet on `agents`).
Parent: `FM-AREQ9`, `FM-AREQ12`.

### RS-AREQ13: The sidebar opens on what needs the operator

The sidebar is managed by the system: it opens on the Requirements tab when its
approval block has content, else on the scope's first tab with changes, and
moves to a new item that needs the operator only when the operator is not
typing in it. Items stay until acted on (level-triggered, `FM-AREQ40`). Parent:
`FM-AREQ10`.

### RS-AREQ14: The same record on every surface

The Requirements tab and the scope groups are served by the review record's
REST route and the ledger's (`GET /api/v1/areqs`, and
`GET /api/v1/manager/changes`, the Manager's active branches, with an optional
`?conversation=<id>` filter for a non-main conversation's default scope), and
the TUI's changes pane prints the same record (RS-AREQ7). Parent: `FM-AREQ11`.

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
- **AREQ cards** are `### <NS>-AREQ<n>` headings. A card runs to the next heading
  of any level. The diff compares card bodies between the before and after text
  of each spec file. Prose outside a card never produces an AREQ change.
- **Renames** become a deletion of the old path and an addition of the new one.
- **Malformed** `--name-status` lines are an error, never silently dropped.

### Milestone parsing

The Tests and Implementation Details tabs read the milestone files through the
shared milestone parser (`crates/ah-rest-server/src/milestone_parser.rs`). The
Spec Changes tab reads the record. Wiring the parser into `ReviewRecord` is
RS2 in the milestone.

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
