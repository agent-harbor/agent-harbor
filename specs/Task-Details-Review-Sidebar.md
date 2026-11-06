---
title: Task Details Review Sidebar
status: Draft
last_updated: 2026-11-05
---

# Task Details Review Sidebar

> **Status:** ☐ Proposed; partly implemented. The record derivation exists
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

### RS-AREQ2: AREQ changes are pinned at the top of Spec Changes

A block titled **AREQ Changes at a Glance** sits at the top of Spec Changes. It
lists every added, modified or removed `<NS>-AREQ<n>` card in the task's spec
files, each with its file and change kind. Parent: `FM-AREQ29`.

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
same record ([CLI/session.md](CLI/session.md), [CLI/review.md](CLI/review.md)).
Parent: `FM-AREQ11`.

### RS-AREQ8: The derivation is pure, deterministic and read-only

Path classification, the AREQ diff and the grouping are functions of their
inputs. The derivation runs no git command and writes no file. The tabs are
views: nothing is written to the repository to render them. Parent: `FM-AREQ29`
("post-hoc review", not pre-approval).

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
