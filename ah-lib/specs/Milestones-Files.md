---
title: Milestone Files Specification
status: Draft
last_updated: 2026-11-18
---

# Milestone Files Specification

## Overview

Milestone files track the implementation progress of Agent Harbor initiatives. They serve as the primary coordination mechanism between AI agents, the Manager Agent, and human reviewers. This specification defines the structure, mandatory properties, update patterns, and linting requirements for milestone files.

Milestone files use **Emacs Org-mode format** (`.milestones.org`) instead of Markdown to enforce stricter structure and enable richer property-based metadata.

## Goals

- Provide a machine-parseable format for tracking implementation progress
- Enable automated verification of cited test names and file paths
- Establish clear patterns for agent session workflows
- Support the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) orchestration
- Eliminate superfluous sections through strict linting
- ☐ Be the durable record of what a campaign changed, structured so that a reviewer's
  view — spec changes, then tests, then implementation details, then code — is
  extracted from the file rather than generated ([Review Record](#review-record))

## File Naming and Location

- Milestone files use the extension `.milestones.org` (or `.plan.org` for campaign plans).
- **Recommended location:** Projects should maintain all milestone and plan files in a dedicated `milestones/` directory at the repository root (e.g., `milestones/<InitiativeName>.milestones.org`). Keeping milestone files in a single top-level directory separates mutable execution ledgers from authoritative specifications, simplifies tooling discovery, and prevents cluttering specification trees.
- **Legacy compatibility:** Placing milestone files in `specs/` or its subdirectories alongside related specification files remains supported for backward compatibility with existing repositories and tooling.
- Naming convention: Files in the `milestones/` directory should be prefixed by date in `YYYY-MM-DD` format (e.g., `YYYY-MM-DD-<InitiativeName>.milestones.org`, such as `2026-09-24-Remote-Mode.milestones.org`) so that entries in the milestones folder are lexicographically sortable by date. Legacy un-prefixed names (`<InitiativeName>.milestones.org`, e.g., `MVP.milestones.org`, `TUI.milestones.org`) remain supported for backward compatibility.
- Large initiatives MAY be split into a milestone wiki. The entry point may be
  either an index `.milestones.org` file or a directory of split milestone pages
  such as `milestones/<initiative>/`.

### Requirements

<!-- cspell:ignore MILEORG -->

#### MILEORG-REQ1 Keep active milestone tracking in Org

Active Agent Harbor milestone work has a canonical Org plan. Open work from a legacy tracker goes into its existing Org plan or a new one. Historical records remain available outside the active milestone directory, with a pointer to their Org successor where one exists. This gives operators and agents one place to update work while preserving implementation and verification evidence. The repository's milestone directory contains zero Markdown status trackers, and the migration inventory accounts for every legacy tracker and its open work.

#### MILEORG-REQ2 Enforce the milestone tracker format

The Agent Harbor repository check rejects tracked `*.status.md` files at any depth under `milestones/`. This prevents a second tracker from appearing in the active milestone directory. A staged legacy tracker fails the check with its path and the Org format to use. Org plans and historical Markdown outside the milestone directory pass the check.

#### MILEORG-REQ3 Verify claims when migrating status records

The remaining legacy status files have canonical Org plans for unresolved milestone work. Preserve the intent and acceptance criteria of each carried item. Retain dated verification results and design evidence in reference documents. A migrated plan claims a current implementation or passing result only when supported by current code, verification, or evidence cited by the governing Org plan. This keeps past observations available while making current claims auditable. The migration inventory accounts for every source and records the evidence or remaining uncertainty for its disposition.

## Property Syntax

**IMPORTANT:** All properties MUST use the `:PROPERTIES:` drawer block syntax, not the single-line `#+PROPERTY:` syntax. This ensures consistent, machine-parseable structure and improves readability.

**Correct (required):**

```org
* Document
  :PROPERTIES:
  :next_steps: Implement feature X; fix test Y
  :last_updated: 2025-12-15
  :current_milestone: M1
  :END:
```

**Incorrect (will fail linting):**

```org
#+PROPERTY: next_steps Implement feature X
#+PROPERTY: last_updated 2025-12-15
```

The linter enforces this requirement and will reject files using the single-line property syntax.

## Supported Layouts

Three layouts are supported:

1. **Inline milestone plan**: one `.milestones.org` file contains all milestone
   headings, deliverables, and verification entries.
2. **Indexed milestone wiki plan**: one root `.milestones.org` file contains
   the authoritative execution index, while each detailed milestone body lives
   in a separate `.milestones.org` page.
3. **Split-only milestone wiki directory**: a directory contains one
   `.milestones.org` page per executable milestone. Each page carries
   `:milestone_id:` and `:milestone_order:` metadata in its page property
   drawer.

The **milestone-wiki layout (2 and 3 above) is the recommended model going
forward** for non-trivial initiatives — an index plus split detail pages, or a
split-only directory — because it keeps each milestone body small enough for
routine agent context while preserving a single authoritative execution index. A
wiki may still group multiple milestones per file where that reads better; the
recommendation is about splitting large plans, not about one-milestone-per-file
as a rule. The single-file **inline** layout remains fully supported and is a fine
choice for small plans.

All three layouts are valid inputs to `ah implement`. Implementations MUST parse
milestones only from the authoritative execution section described below; they
MUST NOT treat arbitrary `**` headings in explanatory sections as milestones.
Milestone tools MUST use an Org-mode parser or AST layer for document
structure. Regexes or line scans are acceptable only inside already-scoped
format-specific content, such as extracting `test_name:` fields from a
`*** Verification` list item after the Org parser has identified the relevant
subtree. A parser that treats every `**` heading in the file as an executable
milestone is not conforming.

## Inline Document Structure

Milestone files have a strict structure with **exactly these sections** in order:

```org
#+TITLE: <Initiative Name> Milestones

* Document
  :PROPERTIES:
  :next_steps: <current next steps - MANDATORY>
  :last_updated: <date YYYY-MM-DD>
  :current_milestone: <milestone ID>
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: <broad goals>
  :related_specs: <links to related specification files>
  :END:

  Brief context and scope of the initiative.

* Milestones

** M0: <Milestone Name>
   :PROPERTIES:
   :status: planned|in_progress|partially_completed|completed|blocked
   :depends_on:
   :END:

*** Deliverables
    - [ ] Deliverable 1
    - [ ] Deliverable 2

*** Spec Changes
    (Populated when the milestone changes a spec; see Review Record)

*** Verification
    - test_name: <greppable_test_name>
      description: <what the test verifies>
      status: pending|passing|failing

*** Implementation Details
    (Populated when milestone work begins)

*** Key Source Files
    - path/to/file.rs - Description of what this file does

*** Outstanding Tasks
    - [ ] Task 1
    - [ ] Task 2

** M1: <Next Milestone>
   ...
```

## Milestone Wiki Structure

Milestone wiki plans are for very large plans where a single file would be too
large for routine agent context. A wiki plan has these parts:

1. **Optional root index file**: an indexed wiki file passed to
   `ah implement --file`.
2. **Detail pages**: one file per implementation milestone or acceptance gate.
3. **Optional navigation sections**: group tables, reading lists, and generated
   prev/next links. These are never authoritative for execution unless they are
   also represented in the execution index.
4. **Split-only directory entry point**: when no root index is kept, the
   directory containing split pages is passed to `ah implement --file`.

### Indexed Root File

An indexed root file MUST contain the normal `#+TITLE`, `* Document`, and
`* Introduction` sections. It MUST also contain one authoritative execution
index in one of these forms:

1. A `* Milestones` section with milestone stubs:

   ```org
   * Milestones

   ** M0: Linux Nix Bootstrap
      :PROPERTIES:
      :status: in_progress
      :depends_on:
      :milestone_file: milestones/implementation/M000-linux-nix-bootstrap.milestones.org
      :END:
   ```

2. A `* Milestone Index` section with one table whose header includes at least
   `Milestone` and `Page` columns. `Title`, `Status`, and `Depends on` are
   allowed but optional:

   ```org
   * Milestone Index
     | Milestone | Title               | Status      | Depends on | Page |
     |---+---+---+---+---|
     | M0 | Linux Nix Bootstrap | in_progress |            | [[./milestones/implementation/M000-linux-nix-bootstrap.milestones.org][M0]] |
   ```

3. A `* Milestone Groups` section with one or more milestone tables under the
   section itself or under group subheadings. This is the preferred shape for
   large human-authored wiki plans because it lets the same grouped overview be
   both readable and executable:

   ```org
   * Milestone Groups

   ** Foundation And Reusable Infrastructure
      Human-readable group context is allowed here.

      | Milestone | Status | Depends on | Page |
      |---+---+---+---|
      | M0 | in_progress | None | [[./milestones/implementation/M000-linux-nix-bootstrap.milestones.org][M0: Linux Nix Bootstrap]] |

   ** Compiler Identity
      | Milestone | Page |
      |---+---|
      | M1 | [[./milestones/implementation/M001-compiler-identity.milestones.org][M1: Compiler Identity]] |
   ```

   A table under `* Milestone Groups` is a milestone table when its header has
   `Milestone` and `Page` columns. Other tables in the same presentation
   section are ignored by execution tools. Tools walk milestone tables in org
   document order and rows in table order. The nearest enclosing group heading
   is presentation metadata; it is not required to be duplicated in a `Group`
   column.

The `* Milestones` stub form is useful when authors want every root entry to
look like a normal milestone heading. The compact `* Milestone Index` form is
useful for generated sortable overviews. The grouped-table form is preferred
when the root file is a wiki landing page intended for humans.

If more than one index form is present, precedence is:

1. `* Milestones` stubs with `:milestone_file:`
2. `* Milestone Index`
3. `* Milestone Groups`

Lower-precedence forms are treated as derived navigation. Generators MUST keep
duplicate representations synchronized, but hand-authored wiki roots SHOULD
avoid duplicate consolidated tables when grouped milestone tables already serve
as the execution index.

The root MAY contain additional top-level sections such as `* Milestone Wiki
Layout` and `* References`. Headings inside those sections are explanatory or
navigational. They MUST NOT be considered executable milestones by
`ah implement`, `ah milestone list`, or milestone lint. `* Milestone Groups`
headings are executable only through milestone-table rows, never by treating
the group headings themselves as milestones.

Root index metadata SHOULD be minimal to avoid drift. The only duplicated data
allowed between a root index row and a detail page is scheduling metadata:
milestone ID, optional title, optional status, optional dependency expression,
and page path. Milestone bodies, deliverables, verification entries,
implementation details, key source files, and outstanding tasks MUST live only
on the detail page.

### Split-Only Directory

A split-only milestone wiki directory is valid when each executable page:

- is a `.milestones.org` file under the directory, discovered recursively;
- contains a `* Split Milestone Page`, `* Milestone Page`, or `* Document`
  property drawer with `:milestone_id:` and `:milestone_order:`;
- contains exactly one executable milestone under `* Milestone Content` or a
  single inline `* Milestones` section;
- stores the executable milestone's `:status:` and `:depends_on:` on that
  detail page.

The directory is the entry point passed to `ah implement --file`. The ordered
execution list is built by sorting pages by numeric `:milestone_order:`. IDs and
orders MUST be unique. There is no generated root-index file to synchronize;
status changes are written back to the split detail page.

### Ordered Milestone Extraction

For a wiki plan, the root index or split-page metadata defines the ordered list
that execution tools consume. `ah implement` MUST extract milestones using this
algorithm:

1. Read the path passed by the user.
2. If the path is a directory, discover split pages recursively, parse their
   page metadata, sort by `:milestone_order:`, and parse each detail page.
3. If the path is a file, choose the authoritative execution index:
   - Prefer `* Milestones` when it contains at least one milestone heading with
     a `:milestone_file:` property.
   - Otherwise use `* Milestone Index` when it contains a milestone table.
   - Otherwise use all milestone tables under `* Milestone Groups`.
   - Otherwise treat the file as an inline milestone plan and parse only the
     `** <ID>: <Title>` headings directly under `* Milestones`.
4. Preserve source order exactly for file-backed indexes, or numeric
   `:milestone_order:` for split-only directories. The first executable entry is
   execution position 1, the second is position 2, and so on.
5. For each entry, build a normalized record:
   - `id`: milestone ID, such as `M0`, `M17B`, `IP-M1`, or `DEL-9` (see
     "Milestone ID Format").
   - `title`: optional human-readable milestone title. If omitted, tools MAY
     derive it from the `Page` link label or from the detail page heading.
   - `status`: optional milestone status. If omitted, the detail page status is
     authoritative.
   - `depends_on`: optional dependency expression. If omitted, the detail page
     dependency property is authoritative.
   - `page`: path to the detail page, relative to the root index file or split
     directory.
6. Reject the plan before launching agents if:
   - an ID is duplicated in the execution index;
   - a split-only directory has duplicate `:milestone_order:` values;
   - a `page` path is missing, escapes the wiki root, or does not exist;
   - the detail page does not contain exactly one executable milestone body with
     the same ID;
   - an indexed root and detail page disagree on a `title`, `status`, or
     `depends_on` value that is explicitly present in the root index;
   - `:current_milestone:` names an ID absent from the extracted list.

Milestone selectors operate on the extracted ordered list:

- `ah implement M17B` selects the entry whose `id` is `M17B`.
- `ah implement M3-M5` selects the contiguous extracted entries from ID `M3`
  through ID `M5`, inclusive. Both endpoints must be present.
- Omitting a selector selects every extracted entry whose status is `planned`,
  `in_progress`, `partially_completed`, or empty, after dependency gating.

Dependency gating uses the extracted list, `:depends_on:` and
`:external_prereqs:`. A milestone can start only when every dependency that
names another extracted milestone is `completed` or `done`, and every
`:external_prereqs:` entry (`<file>#<ID>`, the file resolved relative to the
directory of the plan that names it) names a milestone whose status is
`completed` or `done`. An entry that does not resolve blocks admission and is
reported by `ah milestone check`. Non-ID dependency expressions such as
`MilestoneCoverage(...)` or `computeProfileClosure(...)` are allowed only when
the plan names the milestones they stand for in `:external_prereqs:` or
documents them in a generated dependency closure section; otherwise they are
treated as unresolved dependencies.
☐ Not implemented:
[M45](../../milestones/ah-workflow-commands.milestones.org).

### Detail Pages

Each detail page MUST contain exactly one implementation milestone body. The
body MAY be represented as either:

1. A normal inline plan with `* Document`, `* Introduction`, and `* Milestones`
   containing exactly one `** <ID>: <Name>` heading.
2. A split page with navigation metadata plus a `* Milestone Content` section
   containing exactly one `** <ID>: <Name>` heading.

For indexed wiki roots, the executable milestone heading in a detail page MUST
match the explicitly duplicated metadata in the root index row or stub:

- ID matches the root.
- Title matches the root when the root entry includes a title.
- `:status:` and `:depends_on:` match the root before work starts when the root
  entry includes those columns or stub properties.
- `*** Deliverables` and `*** Verification` are present on the detail page.
- `*** Required Test Roots` MAY be present to give a richer implementation
  handoff checklist; it supplements but does not replace `*** Verification`.

For new split pages, generated page metadata SHOULD use a property drawer under
`* Document`, `* Milestone Page`, or `* Split Milestone Page` instead of
top-level `#+PROPERTY:` lines, so the same linter rules apply to inline and
wiki plans.

### Page Resolution and Updates

`ah implement` resolves `:milestone_file:` and table `Page` links relative to
the root index file. Split-only directory pages are resolved relative to the
directory entry point. When implementing a wiki milestone, agents receive the
detail page path, and also the root index path when one exists.

Milestone state is duplicated in the root index for dashboard and selection
speed. The detail page remains the source of truth for deliverables,
verification entries, implementation details, key source files, and outstanding
tasks. When a milestone status changes in an indexed wiki, the supervisor MUST
update both the detail page and the root index before advancing. In a split-only
wiki directory, the supervisor updates the detail page only.

## Mandatory Properties

### Document-Level Properties

Document-level properties are placed in a `* Document` section at the top of the file (after `#+TITLE`):

| Property              | Required | Description                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| --------------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `#+TITLE`             | Yes      | Initiative name followed by "Milestones"                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `:next_steps:`        | Yes      | Current actionable next steps (updated each session)                                                                                                                                                                                                                                                                                                                                                                                                           |
| `:last_updated:`      | Yes      | Date of last update (YYYY-MM-DD)                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `:current_milestone:` | Yes      | ID of milestone currently being worked on                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `:executive_summary:` | Yes      | One-line (~120 chars) high-level status for dashboard display. Updated by the Manager Agent. Includes any compromises or deviations. ☐ A turn's executive summary may reuse it only when the turn ended because of the plan's progress ([Executive-Turn-Summary.md → ETS-REQ11](../specs/Executive-Turn-Summary.md#ets-req11-the-plan-summary-and-the-managers-say))                                                                                           |
| `:manager:`           | No       | ☐ Alias of the campaign manager that drives this plan (`@<plan-slug>`), written when one is assigned ([Manager-Agent.md → The campaign manager](../specs/Manager-Agent.md#the-campaign-manager)). Empty or absent: no manager is assigned                                                                                                                                                                                                                      |
| `:landing_branch:`    | No       | ☐ The **active branch** this plan's work lands on (operator, 2026-11-19; [Manager-Agent.md → FM-REQ43](../specs/Manager-Agent.md#fm-req43-who-works-on-each-requirement-is-computed-and-the-manager-fills-the-gaps-in-its-journal)): a branch name shared by the workspace's repositories, such as one made with `repro branch` (not required). Plans naming the same branch are grouped under it. Absent: the plan lands on its repository's agentic mainline |

### Introduction Section Properties

| Property             | Required | Description                          |
| -------------------- | -------- | ------------------------------------ |
| `:initiative_goals:` | Yes      | Broad goals of the initiative        |
| `:related_specs:`    | Yes      | Links to related specification files |

### Milestone Properties

| Property             | Required | Description                                                                                                                                                                                                               |
| -------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `:status:`           | Yes      | One of: `planned`, `in_progress`, `partially_completed`, `completed`, `blocked`, `superseded` (the alias `done` ≡ `completed` is also accepted). See [Terminal statuses](#terminal-statuses-completed-blocked-superseded) |
| `:depends_on:`       | Yes      | Space-separated milestone IDs that must already be completed (empty string if no dependencies)                                                                                                                            |
| `:prior_milestones:` | No       | Space- or comma-separated references to prior milestone campaigns or IDs that established relevant groundwork (orients cold-start agents)                                                                                 |
| `:external_prereqs:` | No       | Space- or comma-separated `<file>#<ID>` milestone references into other plan files; each gates admission (see [Ordered Milestone Extraction](#ordered-milestone-extraction))                                              |
| `:complexity:`       | No       | One of `small`, `medium`, `large`. Optional hint that drives `ah implement --milestone-strategy auto` and, through an operator-configured mapping, the TIER the work is given (see below)                                 |
| `:review:`           | No       | `passed <YYYY-MM-DD> by <who>`, written only by a passing `ah review milestone`. See [Review Record](#review-record)                                                                                                      |
| `:requires:`         | No       | Space- or comma-separated executor capabilities the milestone's work needs (`os.windows`, `gpu.metal`, …). See [Platform requirements](#platform-requirements-requires)                                                   |

The optional `:complexity:` property lets a plan author signal how much work a
milestone represents so the executor can pick an inner implementation strategy
without human input. When `ah implement` runs with `--milestone-strategy auto`
(the default), a `large` (complex) milestone is implemented with the
curated-backlog sub-agent loop so it is driven closer to completion before
review, while a `small` milestone is implemented single-shot. `medium` is treated
as `small` unless a project configures otherwise. The property is optional and
backward-compatible: milestones without `:complexity:` default to single-shot.
See [Long-Horizon Task Execution → Inner Per-Milestone Strategy](Long-Horizon-Task-Execution.md#axis-b--inner-per-milestone-strategy-within-ah-implement)
for the full framing. Note this is a coarse _complexity_ hint, not a time/effort
estimate — the [no time/effort estimates policy](#no-timeeffort-estimates-policy)
still applies.

#### Terminal statuses: `completed`, `blocked`, `superseded`

Three of the statuses are **terminal** in the sense that a milestone carrying
them is not part of the default work selection (see
[Ordered Milestone Extraction](#ordered-milestone-extraction)): omitting a
selector picks up only `planned`, `in_progress`, `partially_completed`, and
empty.

`completed` means every deliverable row is addressed, not that every row was
implemented: a row may be addressed as a `finding` or as `not-applicable` by a
named human's decision ([Deliverable Rows](#deliverable-rows)). That is not a
fourth terminal status, because the milestone's work is finished; the gates
list such rows whenever they judge the milestone.

`superseded` names a milestone whose **product path was retired** — the work
will never be done, because a later plan replaced it. It exists because none of
the other four can say that without lying:

- `completed` would claim the work shipped. It did not.
- `blocked` would claim something is in the way that could be cleared. Nothing
  is; the decision was final.
- `planned` / `partially_completed` would put the retired milestone back into
  `ah implement`'s default selection set and dispatch an agent to build a
  product path the project deliberately abandoned.

That last consequence is the concrete cost of NOT having the status, and it is
the same class of failure the [`:requires:` rationale](#why-this-property-set-which-is-deliberately-minimal-admits-this-one)
describes: an agent sent to work that was never the right work, with the
resulting confusion reported as a defect.

A superseded milestone SHOULD say what replaced it, either in prose under the
heading or in a `:superseded_by:` property naming the spec/section or the
milestone IDs that took over. A milestone body is kept, not deleted, because it
remains the record of why the retired approach was tried.

Because `superseded` is terminal-but-not-done, a live milestone MUST NOT
`:depends_on:` a superseded one — dependency gating requires every named
dependency to be `completed`/`done`, so such a plan can never start. Re-point
the dependency at whatever superseded it.

#### Platform requirements (`:requires:`)

Some work cannot run just anywhere. An MSI must be built on Windows, a Metal
shader test needs a GPU that has Metal, a desktop-automation check needs a
display. `:requires:` lets a milestone say so, in the vocabulary the executor
fleet already advertises
([Executor-Enrollment.md §Capability advertisement](../specs/Executor-Enrollment.md)):

```org
** M7: ship the Windows installer
:PROPERTIES:
:status: planned
:depends_on: M6
:requires: os.windows desktop.automation
:END:
```

`ah implement` forwards the list to the loop, which passes it to the
orchestration SDK as `requires`. It is matched — using the fleet's own
placement matcher, not a second one — against the executors the task was
created with. Unsatisfiable requirements are a **placement failure naming the
missing feature**, never a session that ran somewhere wrong. Names are not
validated here: executors may legitimately advertise non-canonical features,
and a file-format linter is the wrong place to own that vocabulary.

##### Why this property set, which is deliberately minimal, admits this one

The [no time/effort estimates policy](#no-timeeffort-estimates-policy) below
exists because an estimate is a **claim about the future that ages into a
misleading promise**. Someone tightened this property set on purpose, and a new
property has to answer to that.

`:requires:` is not an estimate of the work. It is a property **of** the work,
and a falsifiable one: a milestone that says `os.windows` either does or does
not need Windows, the answer does not drift as the campaign runs, and nothing
about it becomes stale. The distinction is the same one `:complexity:` already
turns on — a coarse structural fact about the work, not a prediction about how
long it will take.

The concrete cost of NOT having it is the failure this property exists to
remove: without it a Windows build is dispatched to a Linux executor and the
resulting failure is reported as a code defect, sending an agent to debug a
program that was never wrong. That is a worse outcome than any tidiness gained
by keeping the property set one entry shorter.

#### Tier selection from `:complexity:`

`:complexity:` has a second consequence beside `--milestone-strategy auto`: it
also picks which **tier** the milestone's sessions run at, through a mapping the
operator configures:

```toml
[milestones.complexity-tiers]
small = "cheap"
medium = "standard"
large = "heavy"
```

The mapping is operator-configured rather than built in because which agent
`heavy` means is already the user's decision — that is the whole point of the
tier indirection ([Task-Orchestration-SDK.md §Requirements, not
resources](../specs/Task-Orchestration-SDK.md)). A built-in table
would leave the operator choosing what `heavy` costs but not whether their own
`large` milestones are worth it.

An **absent or unmapped** complexity picks no tier at all, not a default one.
Defaulting would silently promote every `large` milestone in every existing plan
to whatever the operator happens to call their expensive tier — a spend increase
arriving with an upgrade rather than with a decision.

#### No time/effort estimates (policy)

Milestone files **MUST NOT** contain time or effort estimates — no
`:estimated_effort:` / `:estimate:` / `:duration:` property, and no
"~N days/weeks" prose in deliverables or descriptions. Agent-driven
development invalidates human-calendar estimates: the work completes on a
different curve, so an estimate is noise that ages into a misleading promise.
Sequencing is expressed through `:depends_on:` (ordering) and milestone
`:status:` (evidence-derived progress) — **not** durations. Readiness is
derived from passing verification tests, never from an estimate.

#### Dependency Validation Rules

1. Every ID in `:depends_on:` MUST refer to an earlier milestone in the same file.
2. A milestone MUST NOT be marked `in_progress` until all `:depends_on:` milestones and every `:external_prereqs:` milestone are `completed`.
3. `:external_prereqs:` entries MUST be mentioned in the `Introduction/:related_specs:` property.
4. These constraints are authoring requirements; cross-milestone dependency validation is not yet enforced by the linter (planned follow-up).

### Milestone ID Format

Milestone headings and the `:current_milestone:` property use one milestone ID
grammar. An ID is zero or more **prefixes**, each followed by `-`, and then a
**core**:

- A **prefix** is an uppercase letter followed by uppercase letters and digits:
  `IP`, `DEL`, `CXP`, `EVM`, `M`, `S0L`, `P0`.
- A **phase-letter core** starts with an uppercase letter and contains at least
  one digit. Typically it is uppercase letters, an optional `.`, digits, and an
  optional suffix: `M0`, `M0b`, `M17B`, `F.13`, `S.2`, `A.1`. It may follow any
  number of prefixes: `IP-M1`, `P0-M1`.
- A **numeric core** is digits and an optional suffix: `9`, `3a`, `12`. It is
  valid only after at least one prefix: `DEL-9`, `CS-5`, `ID-1`, `CXP-EVM-6`,
  `YH-3a`, `SB-2b`, `M-S0L-12`.

The suffix is letters, digits, `.` and `_`. An ID contains no other characters.
These stay invalid: a bare number (`9`), prose or a name with no digit
(`Base`, `initiative`), and completion words (`COMPLETE`, `CS-Complete`,
`done`, `none`). A prefix-and-suffix form such as `M4-perf` is invalid too,
because its last segment is neither core.

The `:current_milestone:` value may carry a trailing annotation after the ID,
separated by whitespace (e.g. `M7 (completed)`); only the leading token is
checked. In `ah-lib/specs/milestones-file.schema.toml` the grammar is the
regular expression

```text
(([A-Z][A-Z0-9]*-)*[A-Z][A-Za-z0-9_.]*[0-9]|([A-Z][A-Z0-9]*-)+[0-9])[A-Za-z0-9_.]*
```

which the `document.current-milestone` and `milestone.recommended` rules share.
Parsers that locate milestone headings for other purposes (`ah milestone`, the
`js-libs/milestones-file` reader, and the lint rules that check a milestone's
Spec Changes and `addressed:` lines) accept the same shape with lowercase letters
also allowed, so that a heading the strict rule only warns about is still read
as a milestone.

### Deliverable Rows

> **Status:** Approved 2026-11-18 by Zahary Karadjov.

Each list item under `*** Deliverables` whose first line starts with an Org
checkbox is a **deliverable row**. Its checkbox says whether the row is
**addressed**:

| Checkbox       | Meaning                                                                                                                                               |
| -------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `[ ]`          | Not addressed.                                                                                                                                        |
| `[-]`          | Not addressed. Org's partial state, which Org sets on a parent when only some of its checkbox children are ticked; no gate treats it as done.         |
| `[x]` or `[X]` | Addressed. By default this means **implemented**: the row's work was done. A row that was addressed in another way says so with an `addressed:` line. |

**Alternative status.** A ticked row that was addressed without being
implemented carries exactly one `addressed:` line:

```org
*** Deliverables
    - [x] <the row's text, as the plan wrote it>
      addressed: <status> (decided <YYYY-MM-DD> by <decider>) <reason>
```

- **Placement.** The line belongs to the row's own paragraph. It is a
  continuation line, indented deeper than the row's bullet, before any nested
  item or block. Its trimmed text starts with `addressed:`. A line like this
  inside a nested item belongs to that nested row. A line inside a block
  (`#+begin_…`) is not one.
- **`<status>`** is one of a closed set:
  - `finding`: the row's work was attempted, and its outcome is a recorded
    result, not the implementation the row asked for. An example is a
    provider that offers no control to drive. The finding is recorded in the
    row or in Implementation Details, and the decider accepted it as the
    row's outcome.
  - `not-applicable`: the row is conditional ("if no key is provided ..."),
    and its condition did not arise.

  There is no `implemented` keyword: a ticked row with no `addressed:` line is
  implemented.

- **`(decided <YYYY-MM-DD> by <decider>)`** is required:
  - The date is the day the decider decided. It has the strict calendar form
    of a Spec Changes approval: exactly ten ASCII characters, naming a real
    day.
  - The decider is a named human: the operator or the developer who owns the
    plan. It is never an agent. An agent may write the line only to record a
    decision a named human gave, with the date the human gave it, in the same
    way it records an `approved <date> by <who>` approval.
  - The decider is non-empty, contains no `)`, does not start with `@` (an
    agent alias), and is not the bare word `operator`.
- **`<reason>`** is the rest of the line after the closing parenthesis,
  trimmed, and must be non-empty. It says in a few words why the row is
  addressed without being implemented. The detail can stay in the row's text
  or in Implementation Details.

**Nesting.** A nested checkbox row is a row of its own and inherits nothing
from its parent or its children:

- A parent row is ticked only when every checkbox row beneath it is ticked,
  whether implemented or addressed. Org's own `C-c C-c` keeps that invariant.
- A ticked parent with no `addressed:` line of its own counts as implemented.
- Every alternative-status row beneath a parent is still reported on its own
  (see [Closing a Milestone](#closing-a-milestone-ah-milestone-complete)), so
  the parent's tick never hides it.
- A parent gets an `addressed:` line only when the parent itself was
  addressed without being implemented.

**Errors.** `ah lint` reports each of these as an error (schema rule
`deliverables.addressed`), and gate 2 of `ah milestone check` and
`ah milestone complete` refuses on them:

- an `addressed:` line on a `[ ]` or `[-]` row;
- more than one `addressed:` line in a row;
- a status outside the closed set;
- a missing or malformed `(decided <date> by <decider>)`, or a decider that
  breaks the rules above;
- an empty reason.

### Verification Entry Properties

Each verification entry MUST have core identification and status properties, and MAY specify high-assurance verification fields:

| Property              | Required    | Description                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| --------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `test_name`           | Yes         | Verification pointer. Its shape selects one of the pointer forms below, and — except for the command pointer — it MUST resolve inside `file` when `status` is not `pending`.                                                                                                                                                                                                                                                                                                                               |
| `file`                | Conditional | Path to the single file containing the test. **Required** when `status` is non-`pending` _and_ test-existence checking is enabled (`ah lint --check-tests`), **except** for a command pointer, which names an executable invocation rather than a location. The fast pre-commit hook runs `ah lint` without `--check-tests` and validates structure/vocabulary only. Optional when `status` is `pending` (test may not exist yet). Exactly one path: a comma-separated list of paths is NOT a valid value. |
| `description`         | Yes         | Human-readable description of what is verified.                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `status`              | Yes         | Leading token must be one of `pending`, `passing`, `failing`. The past-tense aliases `passed` ≡ `passing` and `failed` ≡ `failing`, and `completed`/`done` ≡ `passing`, are also accepted. A trailing annotation after the verb (e.g. `passed 2026-05-23; 13397 passed, 0 failed`) is allowed and ignored by the linter.                                                                                                                                                                                   |
| `vacuity_guard`       | No          | Assertion or proof that the test does not pass vacuously (e.g., asserts on non-empty results, verified state mutation, or invoked callbacks). Accepted alias: `anti_vacuity`.                                                                                                                                                                                                                                                                                                                              |
| `negative_control`    | No          | Baseline or counter-case verifying the test does not produce false positives on unrelated, empty, or unmodified inputs. Accepted alias: `control_arm`.                                                                                                                                                                                                                                                                                                                                                     |
| `falsifying_mutation` | No          | Intentional code mutation or behavioral inversion applied during test development to confirm the test fails (goes red), proving acceptance criteria genuinely discriminate. Accepted aliases: `mutation`, `falsifier`.                                                                                                                                                                                                                                                                                     |
| `allowed_mocks`       | No          | Explicit rationale for mocked boundaries. If absent, full execution against real compilers, real filesystems, and real OS processes is assumed.                                                                                                                                                                                                                                                                                                                                                            |

### Verification Pointer Forms

A `test_name` is one of exactly six forms. The form is decided by the value
itself, in the order listed; there is no other classification rule, and in
particular **the presence of whitespace in a `test_name` carries no meaning**.

**The value is raw to end-of-line.** The property name is split off at the
first `": "` and everything after it, trimmed, is the value. Nothing inside the
value is interpreted: this is not YAML, so a colon, a comma, a `#`, or a
bracket in the value is ordinary text. That is precisely what lets a
TypeScript title like `EG1: WebUI domain approval dialog` be pointed at
verbatim, with no escaping.

**Surrounding quotes are accepted and stripped.** Because the value is not
YAML, quotes an author adds out of habit would otherwise become part of the
compared string and produce a doubled-quote diagnostic. The linter therefore
removes exactly one matched leading+trailing pair of `'…'` or `"…"` before the
value is classified or compared, so these three pointers are equivalent:

```
    - test_name: EG1: WebUI domain approval dialog
    - test_name: 'EG1: WebUI domain approval dialog'
    - test_name: "EG1: WebUI domain approval dialog"
```

Only one pair is removed, and only when the leading and trailing characters are
the same quote character. Quoting therefore stays a formatting convenience and
never rewrites a title: internal apostrophes (`the agent can't stop`) are
untouched, a value that merely ends in a quote (`renders 'dancing'`) is
untouched, and mismatched or unbalanced quotes are left exactly as written.
Since a pointer whose real title both begins and ends with the same quote
character cannot be expressed, prefer unquoted values — the quoting is an
affordance for authors, not part of the pointer syntax.

1. **Command pointer.** The first whitespace-delimited token of `test_name` is
   one of the runner commands `just`, `cargo`, `npm`, `npx`, `yarn`, `pnpm`,
   `make`, `cmake`, `gradle`, `mvn`, `go`, `python`, `python3`, `pytest`,
   `node`, `deno`, `bun`, `bash`, `sh`, `prek`, `nix`, `nix-instantiate`,
   `git`, `emacs` — and the token is
   followed by at least one argument. The vocabulary is "commands a milestone
   may legitimately ask you to run", not "test runners"; that is why shells,
   `git`, and `emacs` (`emacs --quick --batch … -f ert-run-tests-batch-and-exit`
   is how an Emacs suite runs headlessly) are in it. This is the only form for which `file`
   is optional, because the pointer already says how to run the check. When
   `file` IS given it is still validated: the path must exist, and a `just <target>`
   pointer whose `file` is a Justfile must name a target that Justfile defines.

2. **Justfile target pointer.** `file` names a Justfile (`Justfile` or
   `justfile`). `test_name` is the target name, optionally preceded by the word
   `just` and a space. The target must be defined in that Justfile.

3. **TypeScript/JavaScript pointer.** `file` names a `.ts`, `.tsx`, `.js`,
   `.jsx`, `.mjs`, or `.cjs` file. `test_name` is the **verbatim title** of a
   `it(…)`, `test(…)`, or `describe(…)` block in that file — the title string
   exactly as a human reads it, not a slug invented for the milestone file.
   The linter matches the title against every `it`/`test`/`describe` title
   literal in the file, in any of the three JavaScript quote styles (`'…'`, `"…"`,
   `` `…` ``), with the modifier suffixes (`.only`, `.skip`, `.each`,
   `.concurrent`, `.todo`, `.fails`, `.sequential`, `.for`) accepted, and with
   standard string escapes (`\'`, `\"`, `` \` ``, `\\`, `\n`, `\t`) decoded
   before comparison. A title assembled by template interpolation (`${…}`)
   cannot be pointed at verbatim; give such a test a literal title, or point at
   the enclosing `describe` title instead.

   Titles routinely contain spaces, quotes and backticks. That is expected and
   is not a command pointer — see form 1 for what a command pointer is.

   The title scan is lexical, not a JavaScript parse: a title that appears only
   inside a comment or inside another string literal is still collected, so
   commenting a test out does not by itself turn its pointer red. The `status:`
   field and `ah lint --status-gate`, not this check, are what assert that a
   test actually runs and passes.

4. **C# pointer.** `file` names a `.cs` file. `test_name` is the name of a
   test method declared in that file: an NUnit `[Test]`/`[TestCase]`, xUnit
   `[Fact]`/`[Theory]` or MSTest `[TestMethod]` method, all of which are
   ordinary methods. It must appear as a declaration, its return type
   (`void`, `Task` or `ValueTask`, optionally generic such as `Task<int>`)
   followed by `<name>(`; a call site does not resolve, and the attribute is
   not required (as `#[test]` is not for form 6). A `.`-qualified prefix
   (`Namespace.Class.Method`, as `dotnet test --filter` spells it) is
   accepted; only the final segment is matched. A display name
   (`DisplayName =`, `TestName =`) is not a pointer: name the method. The
   scan is lexical, as form 3's is: a declaration inside a comment still
   resolves. Two kinds of test method are not resolvable, because their
   return type is not one of those named: an NUnit test that returns a
   value for `ExpectedResult`, and one whose generic return type contains
   parentheses (a tuple, `Task<(int, string)>`). Point at either with a
   command pointer (form 1).

5. **Shell pointer.** `file` names a `.sh` or `.bash` file. `test_name` is a
   function the script defines, in either syntax bash accepts: `<name>()`
   (whitespace allowed before the parentheses) or `function <name>` (with or
   without `()`), at the start of a line after optional indentation. A name
   that appears only in a comment, or only as a command, does not resolve.
   A script that is itself one test, with no function per check, is pointed
   at with a command pointer (form 1), such as `bash harness/run-eval.sh`; a
   `file` given with it is validated for existence.

6. **Rust pointer.** Otherwise: `test_name` is a Rust test function name and
   must appear in `file` as `fn <name>(` or `async fn <name>(`. A `::`-path
   prefix (e.g. `spec::tests::test_thing`) is accepted; only the final segment
   is matched against the function definition.

Forms 2–6 are all _test pointers_: `file` is mandatory for them once `status`
is non-`pending` and test-existence checking is enabled, and the linter fails
if the named test cannot be found in the named file. Only form 1 waives `file`.

Test-name uniqueness follows the same split: test-pointer names must be unique
across the whole document (they name one concrete test), while a command
pointer must be unique only within its milestone (the same command legitimately
verifies several milestones).

## Test Name Requirements

Test names must be:

1. **Exist in specified file**: When `file` is provided, the linter verifies the test name exists in that file
2. **Unique**: See the uniqueness rule above — test-pointer names document-wide, command pointers per-milestone
3. **Descriptive**: Indicate what is being tested
4. **Prefixed**: Use consistent prefixes by category:
   - `test_` for Rust unit tests
   - `e2e_` for end-to-end integration tests
   - `smoke_` for smoke tests
   - `verify_` for verification scripts
   - `just` for Justfile targets (e.g., `just test-fuse-basic-ops`)
   - TypeScript/JavaScript pointers take **no** prefix: the pointer is the
     `it()`/`describe()` title verbatim, so that the linter can find it.
   - C# and shell pointers are the method or function name as declared, in
     the convention of the file's own test suite (C# methods are commonly
     PascalCase).

**Examples:**

```org
*** Verification
    ;; Passing test - file is REQUIRED
    - test_name: test_zfs_snapshot_creation
      file: crates/ah-fs-snapshots-zfs/src/lib.rs
      description: Verifies ZFS snapshots are created with correct naming
      status: passing

    ;; Pending test - file is OPTIONAL (test may not exist yet)
    - test_name: e2e_session_branching_workflow
      description: End-to-end test of session branching from timeline
      status: pending

    ;; Failing test - file is REQUIRED
    - test_name: just test-fuse-basic-ops
      file: Justfile
      description: Runs FUSE basic filesystem operations test harness
      status: failing

    ;; TypeScript test - test_name is the vitest it() title, verbatim
    - test_name: refuses a roster that cannot reach the two-perspective floor at all
      file: ah-lib/tests/refinement-roster.test.ts
      description: Verifies a single-perspective reviewer roster is rejected
      status: passing

    ;; Command pointer - file is OPTIONAL (the pointer says how to run it)
    - test_name: cargo test -p ah-fs-snapshots-zfs
      description: Runs the ZFS snapshot crate's test suite
      status: passing

    ;; High-assurance verification with mutation testing and negative control
    - test_name: test_zfs_snapshot_creation
      file: crates/ah-fs-snapshots-zfs/src/lib.rs
      description: Verifies ZFS snapshots are created with correct naming
      status: passing
      vacuity_guard: Asserts snapshot list length > 0 and pool dataset exists
      negative_control: Non-existent pool target returns DatasetNotFound error
      falsifying_mutation: Removing dataset format tag creates snapshot with raw ID, failing assertion

    ;; Strategic mock justification
    - test_name: test_network_partition_recovery
      file: crates/ah-sync/tests/partition_recovery.rs
      description: Verifies reconnection backoff and state reconciliation after partition
      status: passing
      vacuity_guard: Reconciliation epoch advances and backlog drops to zero
      falsifying_mutation: Suppressing heartbeat ACK during reconnect causes timeout error
      allowed_mocks: Simulated socket transport to inject deterministic network partitions without host sleep delays
```

## High-Assurance Verification & Mutation Testing

Milestones serve as authoritative acceptance boundaries. A passing test suite provides high assurance only when tests are proven to actively discriminate bugs rather than passing vacuously or on superficial happy paths.

- **Mutation Testing (`falsifying_mutation`)**: Every critical acceptance gate SHOULD be validated by intentional mutation testing during development. Introduce a concrete mutation (invert a branch condition, omit an essential state write, skip a flush, drop an error check) and confirm the test turns RED. If mutating the core logic leaves the test green, the verification is illusory.
- **Anti-Vacuity (`vacuity_guard`)**: Guard against vacuous green passes. Explicitly verify that collections under test are non-empty, async callbacks actually fire, and expected state mutations have occurred.
- **Negative Controls (`negative_control`)**: Validate that unaffected inputs, unprivileged callers, or unchanged configurations do not trigger false-positive transitions or unexpected side-effects.
- **Mocking Guidance: Strategic Nudge (`allowed_mocks`)**:
  Prefer strong integration tests against real compilers, real filesystems, and real OS processes. Agents frequently overuse mocks, decoupling test suites from real failure modes. However, strategic mocking is justified whenever real execution cannot provide safe, deterministic, or reasonably bounded evidence. The list of legitimate exceptions is open-ended; illustrative examples include:
  - _Duration reduction_: Slashing test runtimes by avoiding physical sleeps, rate-limit backoffs, or long timeouts.
  - _External determinism_: Controlling unstable third-party APIs, remote network jitter, or uncontrollable external services.
  - _Destructive / catastrophic fault injection_: Inducing failures impossible or unsafe on physical hosts (e.g. `ENOSPC`, disk I/O errors, torn writes, corrupted packets, panic recovery).
  - _Blast radius containment_: Preventing destructive host mutation, uncontrolled process spawning, or external system impact.
  - _Quota and cost limits_: Avoiding metered commercial API calls or paid external services.

  When mocks are used, declare `allowed_mocks` with the rationale.

## Review Record

☐ Proposed (2026-10-21). A milestones file is the record a reviewer reads to learn
what a campaign changed, in the order a reviewer cares about it:

1. **Spec changes** — the most important, and never to be missed.
2. **Tests** — what was developed, which pass and which fail.
3. **Implementation details** — the architecture of the change.
4. **Code** — rarely read in full.

**Whether the review passed** is the milestone's `:review:` property (operator
decision, 2026-11-24): a passing `ah review milestone` writes
`:review: passed <YYYY-MM-DD> by <who>` into the milestone's drawer beside
`:status: completed`, and a later passing review rewrites it. Nothing else writes
it: `ah milestone complete` closes a milestone without a review, and an agent
does not hand-edit it. The requirements ledger computes its `reviewed` stage from this
line, separately from `:status: completed`
([Manager-Agent.md → FM-REQ42](../../specs/Manager-Agent.md#fm-req42-the-requirement-lifecycle)).

Agents already maintain these facts as part of their work, so the record costs no
extra tokens, and it outlives the sessions that wrote it as the long-term account of
what the campaign changed. The task-details sidebar
([WebUI-PRD.md → Review sidebar](../specs/WebUI-PRD.md#review-sidebar)) and the
inbox are built from it by a parser, never by a model.

Each of the four is one milestone subsection:

| Reviewer's view        | Subsection                   | What it holds                                                                                                                                                            |
| ---------------------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Spec changes           | `*** Spec Changes`           | One entry per spec file the milestone changed (below)                                                                                                                    |
| Tests                  | `*** Verification`           | The tests the milestone developed or relies on, with their status (unchanged format)                                                                                     |
| Implementation details | `*** Implementation Details` | The architecture of the change: components added or changed, how data and control flow between them, decisions taken and their reasons, deviations from the spec or plan |
| Code                   | `*** Key Source Files`       | The files that carry the change, each with what it does; the view adds the actual diff                                                                                   |

### `*** Spec Changes`

```org
*** Spec Changes
    - spec: specs/Manager-Agent.md
      sections: Manager Roles; Triggers
      summary: Splits the Manager into a fleet manager and campaign managers, and wakes them on events instead of a timer.
      commits: 9f1c2ab 77d0e14
      approval: approved 2026-10-21 by operator (feedback fb-81c2)
```

| Field      | Required | Meaning                                                                                                                                                                                                                                                                                           |
| ---------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `spec`     | Yes      | Path of one changed spec file, from the repository root                                                                                                                                                                                                                                           |
| `sections` | No       | `;`-separated headings the change touches                                                                                                                                                                                                                                                         |
| `summary`  | Yes      | What changes in the specified behaviour, in one or two sentences — not what was edited. "Renames section X" is an acceptable summary only for an editorial change                                                                                                                                 |
| `commits`  | Yes      | The commits that carry the change, space-separated short SHAs                                                                                                                                                                                                                                     |
| `approval` | Yes      | `pending`; `approved <date> by <who>`, optionally followed by one space and a parenthesised note `(<note>)` of free text that is not checked (for example the decision's id or `feedback <id>`); or `editorial` for a change that alters no specified behaviour (typos, links, a moved paragraph) |

The value grammar is the Verification entries' (raw to end-of-line). Keep brackets,
Org markup, embedded colons and quotes in the stored values. For approval
classification only, strip exactly one paired outer ASCII single or double quote,
as for Verification pointers. A spec file
changed in several commits of one milestone has one entry listing all of them; a
spec changed by two milestones has an entry in each.

**Approval.** A spec change the operator has not approved is not done.
`approval: pending` records this state; it is valid during planning and active
implementation and is not a structural lint failure. An approved value reads
`approved <date> by <who>` or `approved <date> by <who> (<note>)`: the word
`approved`, a space, the date, a space, the word `by`, a space, then either
`<who>` alone or `<who>` followed by a space and `(` and ending in `)`. `<who>`
is the text before the first space followed by `(`; it is non-empty after
trimming and contains no `(` or `)`. The parenthesised note is free text that
is never interpreted by the parser: it can name the decision, the direct
feedback request (`feedback <id>`), or anything else that helps a reader verify
the first-hand approval. The date is exactly ten ASCII characters in
`YYYY-MM-DD` form — a four-digit unsigned year, two-digit month and day —
naming a real calendar day (`+2026-11-04`, `20261-11-04` and `2026-02-30` are
malformed). For example, a direct first-hand operator decision reads
`approved 2026-11-04 by operator (feedback <id>)`.

**First-hand human developer requirement in `required` mode.** Although `<who>`
is parsed syntactically as non-empty text, under `[milestones] spec-approval =
"required"` only **first-hand approval by `operator` or a named human
developer** in an untainted developer channel satisfies the gate: an agent, an
owning manager, or a manager or agent relay is not first-hand
approval and must never be recorded as `approved`. An approval covers the exact
commits the entry lists when the developer gave it; a later commit touching the
entry's spec is added to `commits`, and the entry returns to `approval: pending`
until the developer approves it again. (_`[PROPOSED]` — Diff-aware
`design-approved` tier_: because `ah milestone check` cannot yet distinguish an
`<NS>-REQ<n>` or `Design-Principles.md` change from a revisable `Design` change,
every non-`editorial` entry requires first-hand developer `approved <date> by
<developer>` today. A proposed extension introduces a separate
`design-approved <date> by <independent-reviewer> (<note>)` marker accepted by
`ah milestone check` **only** when an automated diff check against `--diff-base`
proves zero `<NS>-REQ<n>`, `Design-Principles.md`, or provenance modifications
and the reviewer is independent of both the author and the author's owning
manager; until implemented, `design-approved` is rejected by the parser and
`[milestones] spec-approval` accepts `"required"` and `"advisory"` only.)

`[milestones] spec-approval = "required"` is the default, including when the
section is absent. `"advisory"` is the only other value. Unknown keys, modes and
malformed configuration values are rejected through ordinary configuration
validation; the existing `complexity-tiers` mapping is independent of this policy.

The per-entry completion gate checks **every** entry of the target milestone.
Every list entry in each matching direct `Spec Changes` subsection, including
headings with a suffix, is a record. Fields come from record paragraphs; nested
source/example blocks and nested lists cannot grant approval. Unstructured list
entries cannot imply approval. Each entry requires `spec`, `summary`, `commits`
and `approval`; missing fields,
duplicate fields and unknown or malformed approvals fail in either mode. An
`approved` or `editorial` entry passes. A `pending` entry refuses completion in
required mode; advisory mode reports each pending entry and permits completion.
`ah milestone complete` and `ah review milestone` use this same gate, including
for a target already recorded as completed. `ah milestone check` applies it to
completed milestones only. Pending entries in other planned or in-progress
milestones do not block the target. An M0/FM0 checkbox is never an approval gate.

### What the gates enforce

The proposed diff-based extension gives `ah milestone check` and
`ah milestone complete` a `--diff-base <REV>` option naming the
commit the milestone's work started from (loops pass the one recorded with
`milestone_started`; [Task-Orchestration-SDK.md → appendMilestoneEntry](../specs/Task-Orchestration-SDK.md#appendmilestoneentry)).
The per-entry approval gate above does not depend on `--diff-base`. The remaining
diff-based review-record rules are proposed. With it, the completion gate adds
these rules, each a deterministic comparison of
the file with `git diff <REV>..HEAD`:

1. Every changed file under the project's spec roots (default `specs/`) has a
   `*** Spec Changes` entry in this milestone, and every entry names a changed file.
2. Every entry's `commits` are in `<REV>..HEAD` and touch its `spec`, and every
   commit in `<REV>..HEAD` that touches an entry's `spec` is in its `commits`.
3. The per-entry approval gate above is satisfied.
4. Every test file the diff adds is the `file` of at least one Verification entry of
   this milestone.
5. Every source file the diff adds outside the spec roots and test directories is
   listed in `*** Key Source Files`.
6. `*** Implementation Details` is non-empty when the diff changes anything outside
   the spec roots.

A failing rule names the file and the rule, so the agent can fix the record in one
step. Without `--diff-base` structural and per-entry completion checks still apply. The
[milestone review prompts](../ah-lib/workflows/milestone-execution/review.md) also ask each
reviewer to check that the record says what the diff does — the part no
comparison can check: a summary that misstates a spec change is a blocking finding.

## Section Lifecycle

### Initial State (Planning Phase)

When a milestone file is first created, it contains:

1. **Introduction**: Context, goals, and links to specs
2. **Milestones**: Each with:
   - Deliverables (checkbox items)
   - Verification (test specifications with `pending` status)
   - Empty Implementation Details, Key Source Files, and Outstanding Tasks

### Active Development Phase

As work progresses on a milestone:

1. **Deliverables**: Checkboxes are marked `[x]` when the row is addressed: implemented, or, with an `addressed:` line recording a named human's decision, addressed another way ([Deliverable Rows](#deliverable-rows))
2. **Verification**: Test statuses are updated to `passing` or `failing`
3. **Implementation Details**: Populated with architectural decisions and technical insights
4. **Key Source Files**: Populated with paths and descriptions of key files
5. **Outstanding Tasks**: Populated with remaining work items

### Partial Completion Phase

When a milestone has significant implementation work done but has remaining tasks
(e.g., CI verification pending, platform-specific testing needed, manual steps remain):

1. Some deliverable checkboxes are marked `[x]`, others remain `[ ]`
2. Some verification tests have status `passing`, others may be `pending`
3. Implementation Details document what has been built
4. Key Source Files are populated for implemented components
5. Outstanding Tasks lists the remaining work
6. Milestone `:status:` property is set to `partially_completed`

This status is appropriate when:

- The core implementation is done but cross-platform verification is pending
- Automated infrastructure is in place but manual steps (e.g., Apple entitlement approval) remain
- The milestone depends on external processes or different build environments (e.g., Linux CI)

### Completion Phase

When a milestone is completed:

1. All deliverable checkboxes are marked `[x]`: every row is addressed. A row
   is implemented unless it carries an `addressed:` line with an alternative
   status (`finding` or `not-applicable`), the reason, and the named human
   who decided it, with the date ([Deliverable Rows](#deliverable-rows)). An
   agent never decides that a row is addressed without being implemented.
2. All verification tests have status `passing`
3. Implementation Details are comprehensive
4. Key Source Files are fully documented
5. Outstanding Tasks are either completed or moved to a new milestone
6. Milestone `:status:` property is set to `completed`

A completed milestone with addressed-but-not-implemented rows is still
`completed`; `ah milestone check` and `ah milestone complete` list those rows
every time they judge it, so a reader never mistakes them for implemented work.
There is no `skipped` milestone status: a plan that says a milestone "is closed
as skipped" closes it as `completed` with its rows `not-applicable`, each with
its reason and decider.

## Session Update Pattern

Every agent session working on a milestone file MUST follow this pattern:

### 1. Session Start

1. Read the current `next_steps` property
2. Identify the `current_milestone`
3. Review the milestone's deliverables and outstanding tasks
4. Begin work on the immediate next task

### 2. During Session

1. Update deliverable checkboxes as items are completed
2. Run verification tests and update their status
3. Add implementation details as decisions are made
4. Add key source files as code is written
5. ☐ Add or extend a `*** Spec Changes` entry in the same commit as each spec change, and ask for approval of any change that is not editorial

### 3. Session End (MANDATORY)

Every session MUST end with a milestone file update that includes:

1. **Update `next_steps`**: What should be done next
2. **Update `last_updated`**: Current date
3. **Update verification statuses**: Run tests and record results
4. **Add any new outstanding tasks**: Issues discovered during session
5. **Update milestone status**: If blocked or completed

**Example session-end commit:**

```org
* Document
  :PROPERTIES:
  :next_steps: Implement CommandChunk IPC message handling; fix flaky e2e_spawn_tree test
  :last_updated: 2025-12-13
  :current_milestone: M2
  :END:

** M2: Stdout/Stderr Chunk Capture
   :PROPERTIES:
   :status: in_progress
   :depends_on: M1
   :END:

*** Deliverables
    - [x] Helper program with mixed output patterns
    - [x] FD tracker for dup/dup2/dup3
    - [ ] CommandChunk IPC message implementation
    - [ ] Integration with recorder pipeline

*** Verification
    - test_name: test_fd_tracker_dup_chain
      description: Verifies FD tracking across dup/dup2/dup3 calls
      status: passing

    - test_name: e2e_mixed_output_capture
      description: End-to-end capture of interleaved stdout/stderr
      status: pending

*** Outstanding Tasks
    - [ ] Fix race condition in e2e_spawn_tree when process exits quickly
    - [ ] Add timeout handling for blocking write syscalls
```

## Allowed Sections

The linter enforces that **only these sections** are present:

### Top-Level Sections

- `* Document` (required) - Contains document-level properties
- `* Introduction` (required)
- `* Milestones` (required)
- `* References` (optional) - Links to related documentation

### Milestone Subsections (under each `** M<N>: <Name>`)

- `*** Deliverables` (required)
- `*** Spec Changes` (required once the milestone changed a spec; see [Review Record](#review-record))
- `*** Verification` (required)
- `*** Modules to Study & Entry Points` (strongly recommended for non-trivial milestones)
- `*** Implementation Details` (optional, required when milestone started)
- `*** Key Source Files` (optional, required when milestone has implementation)
- `*** Outstanding Tasks` (optional)

#### Cold-Start Agent Execution Principle (`*** Modules to Study & Entry Points`)

Autonomous agents dispatched on milestone execution start cold with near-zero prior context. Without specific guidance, agents waste substantial time and token budgets blindly searching large codebases, risk confusing legacy code paths with modern ones, and fail to see non-obvious entry points.

The `*** Modules to Study & Entry Points` subsection directly remedies this by providing:

1. **Symbol-anchored entry points**: Exact file paths paired with concrete function, struct, trait, or method names (e.g. `run_via_engine()`, `AhLib::new()`, `prepareAuthoringWorkspace()`). Pointers MUST anchor on named symbols rather than brittle line numbers alone, which drift quickly as files evolve. Line ranges may be noted as approximate context, but the symbol name is the durable identifier.
2. **Architectural lineage**: Cross-references to predecessor milestones or companion specs that established the subsystem or patterns in use.
3. **Dispatch clarity**: Explicit callouts of legacy paths to avoid or retire versus modern dispatch engines to use.

The following additional subsections are also permitted (matched by title
prefix, so parenthetical qualifiers like `Verification (E.3)` or
`Out of scope (later milestones)` are accepted): `Goal`, `Current Reality`,
`Out of scope`, `References`, `Notes`, `Follow-up Tasks`, `Deferred work`,
`Deferred`, `Deviations`, `Manual steps required`, `Supplementary verification`,
`Modules to Study`.

**Prohibited sections** (will cause linter failure):

- `Overview` (use Introduction instead)
- `Approach` (belongs in specification files, not milestone files)
- `Timeline` (we don't estimate timelines)
- `Dependencies` (document in Introduction's related_specs)
- `Future Work` (use Outstanding Tasks or new milestones)

## Milestone File Linter

The `ah lint` command validates milestone files (dispatched by the `.milestones.org` extension). It is also run automatically by the pre-commit hook.

### Declarative Org-Document Schema & `oq` (`ah-lib/specs/milestones-file.schema.toml`)

Rather than hardcoding Org parsers and structural lint arrays inside Agent Harbor (`crates/ah-cli/src/lint/rules.rs` and `js-libs/milestones-file/src/parser.ts`), general-purpose Org-mode querying, lossless in-place AST mutation, and declarative schema validation belong in **`oq`** (`github.com/agent-harbor/oq` — a standalone public repository providing the `oq` CLI (Cargo package `org-query-cli`) and the `org-query` Rust crate (library name `oq_core`) as the `jq`/`yq`/`taplo` equivalent for Org-mode documents). Agent Harbor defines the structural grammar of `.milestones.org` files (inline plans, indexed wiki roots, split detail pages, and refinement ledgers) declaratively in `ah-lib/specs/milestones-file.schema.toml` alongside `ah-lib/specs/manager-journal.schema.toml` (for Manager Journal entries under the configured `manager-journal-dir`, default `.ah/manager-journal/**/*.org`), and validates and queries both via **`oq`** (`oq validate --schema <schema.toml>`, `oq query`, `oq set`):

- **Clean separation between general Org tooling (`oq`) and Agent Harbor**: `oq` provides general-purpose `jq`-style path queries (`oq '.sections["Milestones"].children[] | select(.properties.status == "in_progress")'`), lossless in-place property/checkbox/list mutations (`oq -i`), and schema enforcement (`oq validate --schema`), while Agent Harbor simply supplies its domain schemas (`milestones-file.schema.toml` and `manager-journal.schema.toml`).
- **How Agent Harbor consumes `oq`** (operator decision 2026-11-08): Rust links the `org-query` crate (imported as `oq_core`) as a Cargo git dependency pinned to a reviewed, published revision. TypeScript runs the `oq` CLI as a subprocess and reads its JSON output (`oq query` emits one JSON value per line; `oq validate` emits one JSON report). Agent Harbor consumes no WASM or TypeScript bindings of `oq`, so no WebAssembly toolchain is part of its build.
  - TypeScript runs the executable named by an explicit `oqPath` option, else by the `AH_OQ_BIN` environment variable, else `oq` resolved from `PATH`; when none can be started it fails with an error that names all three. `oq` reads files only, so text held in memory is written to a private temporary file that is removed when the call returns or throws. The schema is the caller's explicit path, else `specs/<name>.schema.toml` resolved in the `ah-lib-loader` order (`AH_LIB_OVERLAY_DIR`, then `AH_LIB_DIR`, then the checkout's `ah-lib/`), so an `--ah-lib-overlay` schema applies to the TypeScript readers as it does to `ah lint`. The Agent Harbor dev shell provides `oq` built from the revision `Cargo.lock` pins for `org-query`.
  - Every packaged `ah` runtime bundles `oq` (operator decision 2026-11-15). It is built from the revision `Cargo.lock` pins for `org-query` and installed in the directory of the `ah` executable: the Nix packages (`ah`, `ah-release`, `agent-harbor`, `agent-harbor-release`), the native Linux packages and portable tarballs (a static musl build), the Electron packages for Linux, macOS and Windows (`resources/cli/`), and the Nix-built macOS app (`Contents/Resources/cli/`). At start, before it starts any other process, `ah` sets `AH_OQ_BIN` to `oq` (`oq.exe` on Windows) in the directory of its executable, or else in the directory of the file a symbolic link to it resolves to, when `AH_OQ_BIN` is unset, empty or only whitespace and that file exists; every process `ah` starts inherits the value, so the TypeScript readers in its workflows and loops find the bundled `oq` with no configuration. An `AH_OQ_BIN` the operator set is never replaced, even when it names a missing file, and without a bundled `oq` nothing is set and `PATH` applies.
  - `js-libs/milestones-file` admits a document by the schema's diagnostics, in this order: `title.missing`, then `sections.execution`, then `sections.required` (skipped when a caller relaxes the prose sections). The first such error is the parse error, carrying the schema's rule ID, line and message. Every other diagnostic is left to `ah lint`, so incomplete plans stay readable to the execution loops.
  - `packages/workflow-sdk/src/manager-journal.ts` mirrors `ah_domain_types::manager_journal`: an entry is parsed exactly when `manager-journal.schema.toml` reports no error, and a schema that cannot be loaded or evaluated is an error, never a verdict on the entry.
- **Single source of truth across Rust, TypeScript, and agent shell commands**: Title suffixes, required top-level sections (`* Document`, `* Introduction`, and one of `* Milestones`, `* Milestone Index`, `* Milestone Groups`; split detail pages instead require `* Split Milestone Page`, `* Milestone Page` or `* Document`), required `:PROPERTIES:` drawer keys and value patterns/enums (`* Document`: `:next_steps:`, `:last_updated:` `YYYY-MM-DD`, `:current_milestone:` milestone ID, the optional `:manager:` `@<alias>`; `* Introduction`: `:initiative_goals:`, `:related_specs:`; milestone `:status:` in `planned | in_progress | partially_completed | completed | blocked | superseded`, plus the alias `done`), required milestone subsections (`Deliverables`, `Verification`), allowed subsection prefixes (`Spec Changes`, `Deliverables`, `Verification`, `Implementation Details`, `Implementation Notes`, `Key Source Files`, `Modules to Study`, `Outstanding Tasks`, `Goal`, `Current Reality`, `Out of scope`, `References`, `Notes`, `Follow-up Tasks`, `Deferred work`, `Deferred`, `Deviations`, `Manual steps required`, `Required Test Roots`, `Supplementary verification`), prohibited section names (`Overview`, `Approach`, `Timeline`, `Dependencies`, `Future Work`), and the fields of the `*** Verification` and `*** Spec Changes` list entries are declared once in `ah-lib/specs/milestones-file.schema.toml`.
- **List-entry records**: The record rules read an entry as Agent Harbor's Rust readers always have, from the heading's raw lines rather than `oq`'s aligned `fields` view: an item spans from its line to the next non-blank line indented no deeper than its bullet, or to two consecutive blank lines, which end an Org list item; the bullet, counter and checkbox are removed from the first line; every line is trimmed and split at its first `:`, and the name is trimmed and lowercased.
  - `verification.entry` (an error) reads every item of a milestone's first subsection titled exactly `Verification`, nested items and items under its child headings included, whose lines (including nested lists and blocks) carry `test_name`, `file`, `description`, `status`, `vacuity_guard` (alias `anti_vacuity`), `negative_control` (`control_arm`), `falsifying_mutation` (`mutation`, `falsifier`) or `allowed_mocks`; the last line naming a field wins. When no item is an entry, the subsection's lines up to the first line starting with `*` are read as list text (a list inside a literal block). Per entry, in order: a missing `test_name` (nothing else is checked); a missing `description`; a missing `status` or one whose leading token, less trailing `,;:`, is not `pending`, `passing`, `passed`, `failing`, `failed`, `completed`, `done`, `delivered` or `DELIVERED`; an empty high-assurance property. Messages name the `test_name` without one pair of surrounding quotes.
  - `spec-changes.record` (a warning) reads the records the per-entry approval gate reads ([Review Record](#review-record)): each top-level item of every direct subsection whose title starts with `Spec Changes`, in milestones titled `<ID>: <Name>`, numbered across those subsections, with fields from the record's own lines only (nested lists, `#+begin`…`#+end` blocks and a description tag contribute none). It reports the gate's first refusal, with the gate's message: a field named twice, a missing or blank `spec`, `summary`, `commits` or `approval`, or an approval outside the three forms, with the strict calendar date. `pending` is not reported. The message quotes values as the gate's Rust `{:?}` formatting does (`\"`, `\\`, `\t`, and `\u{…}` for control, invisible, space-like and common combining characters); a rarer combining mark or an unassigned or private-use code point in a refused value may be quoted differently. The gate stays the authority on completion. `ah milestone check` and `ah milestone complete` (and so `ah review milestone`) print none of this rule's warnings: their gate 4 judges the records of the milestones it applies to (every completed milestone for `check`, the target for `complete`), and the records of other milestones are left to `ah lint`. Whether the rule stays a warning or becomes an error is an open operator decision.
  - `deliverables.addressed` (an error) reads each checkbox item, nested items included, of every milestone's direct subsection titled exactly `Deliverables`. Its `addressed:` line is a line of the item's own paragraph (not of a nested item or a block) whose trimmed text starts with `addressed:`. Per item, in order, it reports: an `addressed:` line on a `[ ]` or `[-]` item; a second `addressed:` line; a leading token, less a trailing `,;:`, other than `finding` or `not-applicable`; a missing or malformed `(decided <YYYY-MM-DD> by <decider>)`, with the strict calendar date of `spec-changes.record`, or a decider that is empty, contains `)`, starts with `@`, or is the bare word `operator`; and an empty reason. Gate 2 of `ah milestone check` and `ah milestone complete` parses the same grammar and refuses on the same conditions, with the same messages. A differential test keeps the two in agreement, as one already does for `spec-changes.record`.
- **Document modes and diagnostics**: The schema classifies each file into one of the modes `split-detail` (a `* Milestone Content` section), `refinement-ledger` (`* Document` `:generated_by:` is `ah spec refine`, `ah research refine` or `ah plan refine`), `wiki-root` (`* Milestone Index`, `* Milestone Groups`, or `* Milestones` stubs naming `:milestone_file:`) and `inline`. Its rule IDs are `title.missing`, `title.suffix` (a warning; not applied to split pages), `sections.required`, `sections.execution`, `sections.split-metadata`, `document.properties`, `document.last-updated`, `document.current-milestone`, `document.manager` (a non-empty `:manager:` must be one `@<alias>` token), `introduction.properties`, `milestone.required` (status, then the required subsections, per milestone in document order), `milestone.recommended` (a warning: title format, then unexpected subsections), `sections.prohibited`, and the list-entry record rules `verification.entry`, `spec-changes.record` (a warning) and `deliverables.addressed`. `ah lint` prints the schema's diagnostics with the same lines and messages, in the same order, as before the schema existed (`document.manager` and `spec-changes.record` are the rules added with it), each followed by its rule ID in brackets (`[ERROR] Line:9: Document section missing required property: :next_steps:  [document.properties]`); `verification.entry` diagnostics are printed in their entry's place among the Rust Verification rules, after the entry's uniqueness error.
- **Agent Harbor policy outside the schema**: The `#+PROPERTY:` prohibition is evaluated by `ah lint` over `oq`'s keyword data for the document preamble, with Agent Harbor's literal-example exemption: a keyword inside an Org block (`#+begin_…` to `#+end_…`) or a fenced Markdown example (an opening ` ``` ` line up to a closing line that is exactly ` ``` `) is not reported, and a keyword after a closed fence is. `oq` itself is never asked to mask Markdown or to change Org heading semantics. Verification pointer classification and uniqueness, Verification pointer resolution (`--check-tests`) and Key Source Files existence (`--check-paths`) also remain `ah lint` rules.
- **Workspace extensibility without recompiling Rust**: Because `ah-lib/specs/milestones-file.schema.toml` is loaded through `ah-lib-loader` and passed to `oq`, a workspace or `--ah-lib-overlay` can declare additional project-specific properties or subsection prefixes without modifying or recompiling `ah-cli`. A malformed overlay schema is a configuration error that fails `ah lint` before any file is judged.

### Validation Rules

#### Property Syntax Validation

1. All properties MUST use `:PROPERTIES:` drawer blocks, not `#+PROPERTY:` syntax
2. Document-level properties MUST be in a `* Document` section
3. Section properties (e.g., milestone `:status:`) MUST be in property drawers
4. No `#+PROPERTY:` lines are allowed anywhere in the file (except in code blocks)

#### Structure Validation

1. `* Document` section exists with required properties (`:next_steps:`, `:last_updated:`, `:current_milestone:`)
2. `* Introduction` section exists with required properties (`:initiative_goals:`, `:related_specs:`)
3. `* Milestones` section exists
4. Each milestone has required subsections (Deliverables, Verification)
5. No superfluous sections exist
6. `*** Spec Changes` entries have `spec`, `summary`, `commits` and `approval`, and `approval` uses one of its three forms (schema rule `spec-changes.record`; a warning, the per-entry approval gate refuses completion)
7. Every `addressed:` line in a deliverable row is on a ticked row, is the row's only one, and has a known status, a well-formed `(decided <date> by <decider>)` and a non-empty reason ([Deliverable Rows](#deliverable-rows); schema rule `deliverables.addressed`, an error, in every milestone whatever its status)

#### Test Name Validation

Test-existence validation is opt-in: it runs only under `ah lint --check-tests`.
Plain `ah lint` — which is what the fast pre-commit hook runs — validates
structure and vocabulary only. Rules 1 and 2 below therefore describe
`--check-tests` behaviour; rules 3–5 apply always.

1. For test pointers (see [Verification Pointer Forms](#verification-pointer-forms),
   forms 2–6) with `status: passing` or `status: failing`:
   - `file` property MUST be present
   - `file` MUST name exactly one path, and that path MUST exist in the repository
   - `test_name` MUST resolve within the specified `file`, per that pointer's form
2. For tests with `status: pending`:
   - `file` property is optional
   - If `file` is provided, the path is validated; the test name is not, because
     the test may not exist yet
3. A **command pointer** (form 1) is the sole exemption from rule 1's `file`
   requirement, and only from that clause: if it carries a `file`, the path and
   (for a Justfile) the target are still validated. No other `test_name` shape
   waives the `file` requirement.
4. Test names follow naming conventions (prefixes)
5. No duplicate test names within the document for test pointers; no duplicate
   command pointer within a single milestone

#### Path Validation

Key Source Files path validation is opt-in and runs only under
`ah lint --check-paths`, for the same reason `--check-tests` is opt-in: the
pre-commit hook must stay fast and must not fail on paths a not-yet-committed
milestone plan legitimately names ahead of time.

1. Each path in Key Source Files exists in the repository
2. Paths use correct relative format from repository root

#### Property Validation

1. `status` properties use valid values
2. `test_name` entries have all required fields
3. `last_updated` is a valid date

### Creating Milestone Files

```bash
# Create a new milestone file with standard structure
ah milestone create My-Feature

# Create with custom location and milestone count
ah milestone create --dir specs/AgentHarborFS --milestones 5 Branch-Support
```

The `ah milestone create` command generates a new `.milestones.org` file with the correct structure: `#+TITLE`, `* Document` with required properties, `* Introduction`, and `* Milestones` with the specified number of milestone stubs.

### Closing a Milestone: `ah milestone complete`

Milestone closure goes through the **`ah milestone complete <id>`** gate rather
than an agent hand-editing `:status:`. The command is _check-then-close_: it runs
`ah lint` plus the `ah milestone check` gates (structural integrity, all
deliverables marked `[x]`, verification criteria satisfied, and per-entry spec
approval satisfied) and **only if all
gates pass** flips the milestone's `:status:` to `completed`. If any gate fails it
exits non-zero, prints the failing gate, and leaves `:status:` unchanged.

```bash
# Close M2 only if lint + completion gates pass; otherwise fail loudly
ah milestone complete M2
```

This complements `ah milestone check` (which only _checks_ and never writes).

**Deliverable completeness (gate 2)** applies to every completed milestone for
`check` and to the target for `complete`. It passes when every deliverable row
is ticked and every `addressed:` line is well formed
([Deliverable Rows](#deliverable-rows)). A row with an alternative status counts
as addressed. It never counts as implemented, and it is never silent: for each
judged milestone that has such rows, the gate prints them after its PASS or
FAIL line, one per row, in document order:

```text
  [2/4] Deliverable completeness... PASS
    VMP-M8 addressed, not implemented: 1
      not-applicable (decided 2026-11-18 by Zahary Karadjov): If no key is provided, the milestone is closed as skipped with that reason. ...
        reason: the operator provided the Gemini API key and the bench ran, so the no-key branch did not arise
```

Each listed row shows its status, its decision, the first line of its text
(after the checkbox) and its reason. A failing gate prints the list too, after
the rows that failed it (unticked rows, then malformed `addressed:` lines,
each naming the milestone and the row). `ah milestone complete` requires
nothing beyond gate 2 for these rows. When it closes the milestone, its final
line adds the count, e.g. ``All gates passed. Milestone VMP-M8 status set to
`completed` (1 deliverable addressed, not implemented).``

Every orchestrator — fixed loop, Manager-assisted, or fully agent-driven — should
use `ah milestone complete` as the enforced boundary gate, because agents given
only prompt instructions routinely forget to update the milestone file correctly.
See [Long-Horizon Task Execution → The Enforced Boundary Gate](Long-Horizon-Task-Execution.md#the-enforced-boundary-gate-ah-milestone-complete)
and the [CLI reference](CLI.md) for the full command specification.

### Linter Commands

```bash
# Lint all AH-specific files (discovers .milestones.org files automatically)
ah lint

# Lint a specific milestone file
ah lint specs/MVP.milestones.org

# Lint with auto-fix (where possible)
ah lint --fix specs/MVP.milestones.org

# Additionally verify that every non-pending verification pointer resolves
ah lint --check-tests specs/MVP.milestones.org

# Additionally verify that every Key Source Files path exists
ah lint --check-paths specs/MVP.milestones.org
```

`--check-tests` and `--check-paths` are opt-**in**. Plain `ah lint` runs the
structure/vocabulary checks only, which is what the `milestone-lint` pre-commit
hook invokes.

### Linter Output

```
$ ah lint specs/R9.milestones.org

specs/R9.milestones.org:
  [ERROR] Line 45: Test 'test_nonexistent_function' not found in codebase
  [ERROR] Line 67: Path 'crates/missing/src/lib.rs' does not exist
  [WARN]  Line 23: Section 'Future Work' is not allowed; use Outstanding Tasks
  [ERROR] Line 1: Missing required property 'next_steps'

3 errors, 1 warning
```

## Example Complete Milestone File

```org
#+TITLE: Command Tracing Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement CommandChunk message handling in ah-recorder
  :last_updated: 2025-12-13
  :current_milestone: M2
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Surface shell/tool commands executed by recorded agent sessions
  :related_specs: [[file:ah-agent-record.md][ah-agent-record.md]], [[file:Command-Execution-Tracing.md][Command-Execution-Tracing.md]]
  :END:

  Task R9 requires command output capture for debugging agent sessions.
  The implementation uses a cross-platform interpose shim to observe
  process launches and stdout/stderr writes.

* Milestones

** M0: Shim Bootstrap & Injection Smoke Tests
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] Scaffold ah-command-trace-shim crate with platform modules
    - [x] macOS DYLD_INSERT_LIBRARIES loader
    - [x] Linux LD_PRELOAD loader
    - [x] Integration test suite for injection

*** Verification
    - test_name: e2e_shim_injection_smoke
      file: crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs
      description: Verifies shim loads and performs handshake on both platforms
      status: passing
      vacuity_guard: Asserts handshake frame count > 0 and socket state == Connected
      negative_control: Non-injected child process exits cleanly with no IPC handshake frames
      falsifying_mutation: Inverting handshake ACK check in shim causes test timeout and failure

    - test_name: test_shim_disabled_dormant
      file: crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs
      description: Verifies shim stays dormant when AH_CMDTRACE_SOCKET is unset
      status: passing
      negative_control: Socket connection attempts remain exactly zero
      falsifying_mutation: Removing unset check causes dormant process to attempt connection

*** Implementation Details
    The shim uses a layered architecture with platform-agnostic core logic
    and platform-specific adapters. Communication uses SSZ over Unix sockets.

*** Key Source Files
    - crates/ah-command-trace-shim/src/lib.rs - Core initialization
    - crates/ah-command-trace-shim/src/platform/linux.rs - Linux LD_PRELOAD
    - crates/ah-command-trace-shim/src/platform/macos.rs - macOS DYLD hooks
    - crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs - E2E tests

** M1: Sub-Process Detection Harness
   :PROPERTIES:
   :status: completed
   :depends_on: M0
   :END:

*** Deliverables
    - [x] spawn_tree test helper binary
    - [x] Intercept fork/vfork/clone/posix_spawn/exec*
    - [x] CommandStart IPC frames

*** Verification
    - test_name: e2e_shim_records_spawn_tree
      file: crates/ah-command-trace-e2e-tests/tests/subprocess_detection.rs
      description: Verifies subprocess detection and CommandStart IPC
      status: passing

    - test_name: e2e_shim_stress_burst
      file: crates/ah-command-trace-e2e-tests/tests/stress.rs
      description: Stress test with 200 rapid subprocess creations
      status: passing

*** Implementation Details
    Extended shim to intercept all process creation syscalls. Added
    deterministic CommandStart IPC frames with PID, PPID, argv, env hash.

*** Key Source Files
    - crates/ah-command-trace-e2e-tests/src/bin/spawn_tree.rs - Test helper
    - crates/ah-command-trace-shim/src/posix.rs - POSIX hook implementations

** M2: Stdout/Stderr Chunk Capture
   :PROPERTIES:
   :status: in_progress
   :depends_on: M1
   :END:

*** Deliverables
    - [x] mixed_output test helper binary
    - [x] FD tracker for dup/dup2/dup3/fcntl
    - [ ] CommandChunk IPC message implementation
    - [ ] Recorder pipeline integration

*** Verification
    - test_name: test_fd_tracker_dup_chain
      file: crates/ah-command-trace-shim/src/fd_tracker.rs
      description: Verifies FD tracking across dup operations
      status: passing

    - test_name: e2e_mixed_output_capture
      description: End-to-end capture of interleaved stdout/stderr
      status: pending

    - test_name: e2e_large_burst_chunks
      description: Verifies chunking behavior for large output bursts
      status: pending

*** Implementation Details
    FD tracker observes dup/dup2/dup3/fcntl(F_DUPFD*) to maintain mapping
    of which FDs correspond to stdout/stderr.

*** Key Source Files
    - crates/ah-command-trace-shim/src/fd_tracker.rs - FD tracking logic
    - crates/ah-command-trace-e2e-tests/src/bin/mixed_output.rs - Test helper

*** Outstanding Tasks
    - [ ] Implement CommandChunk message in ah-command-trace-proto
    - [ ] Add chunk sequence numbering for ordering
    - [ ] Handle non-blocking writes without busy loops
    - [ ] Integrate with ah-recorder pipeline
```

## Integration with Long-Horizon Task Execution

Milestone files are the primary artifact consumed by the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) orchestration:

1. **Manager Agent reads milestone file** to understand current milestone and next steps
2. **Implementation agent works** on tasks from current milestone
3. **Session ends with mandatory milestone file update** including next_steps
4. **Manager Agent reviews update** and decides whether to:
   - Continue on current milestone
   - Launch code review agents
   - Request revisions
   - Advance to next milestone

See [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) for full workflow details.

## Cross-References

- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — the execution framework that consumes milestone files
- [Manager Agent](Manager-Agent.md) — reads milestone files for task context and milestone tracking
- [Semantic Index](Semantic-Index.md) — indexes milestone files as `doc_type: "milestone"` for semantic search
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
