---
title: Issue Files Specification
status: Draft, Needs-Implementation
last_updated: 2026-11-15
---

<!-- cspell:words beads uninvestigated misreadable unpushed checkability parentheticals unconfirmable -->

# Issue Files Specification

## Overview

Issue files record defects, gaps, and documentation/behaviour mismatches found in
the software a repository owns. One file per issue, under `issues/` at the
repository root, closed by deletion. This specification defines the filename
convention, the document structure, the required properties and their order, the
required sections, the `:status:` vocabulary, how repository ownership resolves,
and what makes an issue file a valid artifact for `issue.confirmed`
verification. All of it is checkable, because an org file is a data format
(§ "Why the data-format property is load-bearing").

It exists because **other components already depend on issue files and have
nothing normative to depend on**. The notification channel admits an
`issue.confirmed` event against a file under `issues/`; the directory name is
hard-coded in the substrate; and the only written description of the format is a
methodological guide that opens by declaring itself project-agnostic and
overridable. This document is the normative source those components were
missing.

**Why this directory.** [`ah-lib/AGENTS.md`](../AGENTS.md) categorizes
`ah-lib/specs/` as:

> - Formal machine-parseable format specifications (e.g. `Milestones-Files.md`, `Feature-Catalog.md`).

— `ah-lib/AGENTS.md` § "Category 2: Task Skills & Implementation Guidance"

and lists `Recording-Issues.md` under **guides**, in the same section. The
precedent for splitting a format out of a guide and citing it from top-level
`specs/` is `Feature-Catalog`:

> For the file format specification used by agents, see `ah-lib/specs/Feature-Catalog.md`.

— `specs/Feature-Catalog-WebUI.md:8`

Measured at `3ebbf93ae8`, the citation traffic runs the same way: **20**
references across **11** files under top-level `specs/` point into
`ah-lib/specs/`, while before this document `ah-lib/specs/` pointed back out
**three** times in total, all from `ah-lib/specs/Milestones-Files.md` (lines 441,
496 and 1189 — and the first two carry a `../specs/` prefix that does not
resolve from `ah-lib/specs/`, so they are broken links rather than working
reverse citations). The convention is that top-level specs cite format specs,
and this file is on the cited side of that arrow.

The process that _produces_ an issue file — the command surface, the
configuration, the fork, the fix-now policy — is **not** here. It is
[`specs/Agentic-Issue-Tracking.md`](../../specs/Agentic-Issue-Tracking.md),
because it describes behaviour of the `ah` binary rather than a file format an
agent writes. That is the same split as `Feature-Catalog` /
`Feature-Catalog-WebUI`.

## Goals

- Give `issue.confirmed` verification something structural to check, instead of
  a filesystem property.
- Pin a `:status:` vocabulary, which today does not exist, and make it the same
  property the sibling milestone artifact already carries.
- Make "which repository owns this issue" a resolvable question rather than a
  judgement call.
- Separate the format (checkable) from the method (not checkable), and say which
  is which, so a linter can be written against this document alone.

## Non-goals

- **How to write a good issue.** Searching before filing, grounding an
  expectation in a specification quote, syncing to mainline first, and the
  judgement that separates a defect from conformant-but-disliked behaviour all
  live in [`Recording-Issues.md`](../guides/Recording-Issues.md). See
  § "What stays in the guide".
- **Replacing that guide.** This document constrains the artifact; the guide
  governs the decision to produce one. A project may replace the guide (see
  § "What stays in the guide") and still owe this format.

## The Format Family: Org Files

Issues and plans are **org files**. Five reasons, and the fifth is the one the
substrate depends on:

- **GitHub renders them.** An org file is a document in a pull request and in a
  repository browser, not an attachment someone has to download.
- **Editors support them well.** Org-mode has mature support across editors, so
  a human reading or editing a record is not fighting the format.
- **They are close to plain text, and therefore agent-friendly.** An agent reads
  and writes them with no parser, no schema registry and no serialization
  library.
- **Terms in them are grep-discoverable.** A search for a term in the corpus is
  a search over the records themselves, which is the property the whole
  file-per-issue layout exists for.
- **They are a data format.** An org file is parseable structured data,
  comparable to JSON, not prose that happens to have headings. Property drawers
  are key/value data; headings are a tree.

The first four are about **access** — who can read a record and how cheaply.
The fifth is about **checkability**, and it is why this specification can exist
as something other than advice.

### Why the data-format property is load-bearing

**A format specification over prose is a style guide nobody can check. A format
specification over a data format is a parser plus a rule set.** That is the
whole difference between this document and the guide it was split out of, and it
is the reason the substrate can depend on the format instead of hoping agents
follow a guide.

Agent Harbor already takes advantage of this for the sibling artifact. `ah lint`
parses `:status:`, `:complexity:` and the verification entries out of
`.milestones.org` and enforces a vocabulary on them
([`Milestones-Files.md`](Milestones-Files.md) § "Property Validation":
"`status` properties use valid values"). The same spec states the structural
half of the choice:

> Milestone files use **Emacs Org-mode format** (`.milestones.org`) instead of
> Markdown to enforce stricter structure and enable richer property-based
> metadata.

— `ah-lib/specs/Milestones-Files.md` § "Overview"

Three consequences follow, and each is worth drawing explicitly.

**1. `issue.confirmed`'s bar can become structural.** The admission check is
non-emptiness today (§ "What the check is today"). A drawer is key/value data, so
"has a `:status:` from a closed set" is a property read rather than prose
parsing. § "The structural bar" is what that becomes.

**2. It collapses a gap the beads comparison found into the same answer.**
`docs/research/Beads-Issue-Tracker-Comparison.md` § "Corpus hygiene" records
`bd lint` ("Check issues for missing recommended sections based on issue type")
and `bd doctor --check conventions` against Agent Harbor having nothing for
`issues/`, labelled a **missing command** and judged "Yes, strongly". Its stated
reason is the dispatch set:

> `ah lint` exists and its help reads "Lint AH-specific files (.milestones.org, .status.org, .plan.org)" — `issues/` is not in the dispatch set

Issues as org means `ah lint` can take `issues/*.org` **through machinery it
already has** — the same org parser, the same property-drawer reader, the same
vocabulary enforcement. So the format decision and that missing-command gap are
**one piece of work, not two**. Had issues stayed Markdown, closing the gap
would have meant a second parser and a second rule engine for a second format.

**3. The measured corpus defects become rules rather than exhortations.** Every
defect the research measured is a rule a linter over a data format can enforce,
and none of them is a rule prose can. § "Linting" lists them as the initial rule
set this specification requires.

### The extension is `.org`

Chosen for **uniformity** with plans rather than for any property `.md` lacks:
one format family, one property syntax, one `:status:` property, and one set of
habits for a reader who moves between an issue and the milestone it has no home
in.

Measured at `3ebbf93ae8`, the corpus has not moved yet:

| Directory     | `.md` | `.org` |
| ------------- | ----- | ------ |
| `issues/`     | 52    | 0      |
| `milestones/` | 55    | 162    |

So every structural rule below describes the **target** format, and
§ "Planned changes" specifies the migration. Both the Markdown corpus and the
org format are described where the difference matters, because during the
migration a reader will see both.

**The extension carries no type information, and does not need to.** `issues/`
and `milestones/` are separate directories, and that separation is what
distinguishes the two artifacts. A file's kind is its location.

## File Naming and Location

```text
<repo-root>/issues/YYYY-MM-DD-<kebab-case-slug>.org
```

- The directory is `issues/` at the **repository root**, and it is what makes a
  file an issue. The substrate resolves it without consulting configuration:
  `pub const ISSUES_DIR: &str = "issues";`
  (`crates/ah-notification-routing/src/agent_session_producers.rs:803`), joined
  as `workspace.repo_root.join(ISSUES_DIR)` (`:1197`). A project that moves the
  directory loses `issue.confirmed`.
- **`YYYY-MM-DD` is the filing date**, ISO 8601, and it is specified because it
  is part of the identity rather than decoration. It makes a directory listing a
  timeline; it is what lets git history serve as the archive after the file is
  deleted; and it is the only record of when an issue was filed once the file is
  gone. It is **not** re-dated when the issue is narrowed, re-verified, or
  re-classified; those go in the property drawer. `:recorded:` must equal it, so
  the two cannot drift.
- The slug names the **defect**, not the first symptom observed, over
  `[a-z0-9-]`.
- The filename must be a bare name: no path separator and no `..`. The channel
  accepts the slug only as a name over the charset `[A-Za-z0-9._-]`
  (`specs/Agent-Notification-Channel.md` § "An issue was confirmed"), so a file
  whose name leaves that charset cannot be confirmed.

Measured at `3ebbf93ae8`: all 52 live files in `issues/` conform to this pattern
apart from the extension, and 93 files have been filed and 41 deleted since
2026-09-26.

### Resolving a Bare Name in `show`

`ah agent issue show` takes a bare name and resolves it to a directory. It does
so from the extension today, and says so:

> The directory it is resolved in comes from the extension: `.md` is an
> issue, `.org` a milestones file, `.json` a structured reviewer report.

— `crates/ah-cli/src/agent/issue.rs:485`, asserted by
`the_extension_chooses_the_directory_the_name_is_resolved_in` (`:630`)

With issues as `.org`, `.org` would name both an issue and a milestones file, so
that inference needs replacing.

**`show` takes the same `--issue` / `--milestone` / `--report` selectors
`ah agent issue confirmed` already declares as an `ArgGroup`
(`crates/ah-cli/src/agent/issue.rs:153`), defaulting to `--issue` when none is
given** — chosen over any filename-based rule because it reuses one existing
mechanism for naming an artifact's kind across the whole command group, and
because `show`'s overwhelmingly common caller is a reader following an
`issue.confirmed` event's `follow_up`, for which `issues/` is the right default
and a bare name stays enough. **IMPLEMENTED**, by M1 of
`milestones/2026-10-07-agentic-issue-tracking.milestones.org`, and asserted by
`test_the_selector_chooses_the_directory_and_issue_is_the_default`. The
`follow_up` a milestones-file confirmation carries gained `--milestone` in the
same change (`confirmation_follow_up`), because `--issue` being the default
would otherwise have sent it to `issues/`.

## Repository Ownership

A workspace may contain more than one repository with its own `issues/`
directory. At `3ebbf93ae8` this repository has two: `issues/` (52 files) and
`platform/issues/` (1 file).

**The owning repository is the one that owns the software the defect is in.** The
rule is the guide's:

> In the repository that owns **the software the defect is in** — not the repository
> where you noticed it, and not the repository of a consumer that it breaks.

— `ah-lib/guides/Recording-Issues.md` § "Where the file goes"

This specification makes that **resolvable** rather than left to judgement, and
makes it checkable:

1. **The `Observed in` cell names the owning repository**, not the tree the agent
   was working in. Its first token is the repository name.
2. **An issue whose `Observed in` repository has its own `issues/` directory
   reachable from the same workspace is mis-filed** if it does not live in that
   directory. This is mechanically decidable: resolve the first token of
   `Observed in` against the workspace's repository set, and compare the
   resulting root to the file's own repository root.
3. **A defect spanning two repositories gets one file in each**, cross-referenced
   under `* Related`, each describing only its own half. Neither file's
   `Observed in` names the other repository.
4. **Where a project separates specifications from implementation**, the specs
   repository owns an issue whose `Expected` is a specification defect, because
   that is where the expectation lives.

Measured at `3ebbf93ae8`: the leading token of `Observed in` is `agent-harbor`
in 47 of 52 files and `platform` in 5. `platform/issues/` exists. So **5 of 52
are mis-filed by rule 2** — the destination exists, the rule is written down, and
nothing resolves it for the agent. A further 2 files are observed in
`agent-harbor` but name a `platform` commit parenthetically, so a naive grep for
`platform` in the row returns 7 and must not be read as 7 mis-filings.

## The Repository Policy

Issues and milestones are **typically placed in separate repositories**, each
with a `latest` branch to which **all changes are pushed immediately**.

That is a policy about where the files live and when they are published, and it
has one consequence that matters for every reader of this format: **claiming an
issue is a file edit followed by a push**, and git's ordinary conflict
resolution is what signals a potential conflict. Two agents that claim the same
issue produce two commits touching the same line of the same file; the second
push is rejected, and the agent that lost sees it in the push's own output.

**This is a policy, not a transaction.** State plainly what it does and does not
give:

| It gives                                                                                                                 | It does not give                                                                                                                  |
| ------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------- |
| **Detection** of a concurrent claim, by the same mechanism that detects any concurrent edit.                             | **Prevention.** The window between reading an unclaimed issue and landing the claim is real, and nothing closes it.               |
| A **durable, attributable record** of who claimed what and when, in the commit.                                          | **Atomicity** across the read and the write. There is no compare-and-set.                                                         |
| **No new machinery.** The signal is `git push`'s rejection, which every agent and every human already knows how to read. | **A resolution.** Git reports the conflict; deciding who keeps the claim is the agents' or the humans' problem, not the format's. |
| A **short** window, because changes are pushed immediately rather than batched to the end of a session.                  | **A bound** on that window. "Immediately" is an instruction, and how fast it happens is not a property of the repository.         |

Immediate push is what makes the window short enough for the policy to work.
`Recording-Issues.md` § "Before filing — in this order" already requires it, for
the adjacent reason:

> **Push immediately.** An issue is recorded when it is on the mainline branch,
> not when it is in your working tree. Do not batch them to push at the end of a
> session; the point of the record is that other people can see it.

**The separate-repository half is already in effect, and measured.** Commit
`fc307e787a`, "docs(issues): Move the repro.nim stdlib-import issue to
agent-harbor-pm", deleted an issue from `issues/` and re-filed it in a third
repository, and its message records the policy:

> agent-harbor's issues now live in agent-harbor/agent-harbor-pm under
> project-management-repositories.md.

That is the repository-ownership rule above being exercised rather than
restated, and it is why the count in this document moved from 53 to 52 while
nothing was closed. A reader should expect the set of repositories a filing can
go to to be larger than the set visible in any one checkout, which is what
`[[issues.tracker]]` in
[`specs/Agentic-Issue-Tracking.md`](../../specs/Agentic-Issue-Tracking.md)
§ "Configuration" enumerates.

## Document Structure

An issue file is an org document with a title line, one `* Issue` section
carrying a property drawer, and the body sections. It follows
[`Milestones-Files.md`](Milestones-Files.md)'s shape directly rather than
transliterating the Markdown table it replaces.

```org
#+TITLE: <One-line statement of the defect>

* Issue
  :PROPERTIES:
  :status: filed|provisional|open|in_progress
  :recorded: YYYY-MM-DD
  :observed_in: <repo> @ <short sha>
  :area: <path or subsystem>[, <path or subsystem>...]
  :END:

* Observed

  What actually happened. Exact output, quoted.

* Expected

  What should have happened, citing the document that says so. If nothing
  does, begin with "Not specified. Proposed:".

* Evidence

  The command or file that produced the observation, so someone else can
  reproduce it. If a claim is inferred rather than measured, say so.

* Suggested direction

  A view on the fix and its trade-off, if there is one. Omit the section
  entirely when there is not.

* Related

  Other issues, plans or specifications this touches. `None.` if there are
  none.
```

### Property syntax

**All properties MUST use the `:PROPERTIES:` drawer block syntax, not the
single-line `#+PROPERTY:` syntax**, for the reason the sibling spec gives: it
"ensures consistent, machine-parseable structure and improves readability"
([`Milestones-Files.md`](Milestones-Files.md) § "Property Syntax"). A file using
`#+PROPERTY:` lines fails linting, and the rule is the same rule — not a
parallel one — so a reader who knows one artifact knows the other.

### Required properties

Four, in the `* Issue` drawer, in this order:

| Property        | Content                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------- |
| `:status:`      | One value from § "The `:status:` vocabulary", optionally followed by a qualifier (see that section). |
| `:recorded:`    | `YYYY-MM-DD`, matching the filename's date.                                                          |
| `:observed_in:` | `<repo> @ <short sha>`. The first token is the **owning** repository (§ "Repository Ownership").     |
| `:area:`        | One or more paths or subsystem names, comma-separated. Each path must exist in the owning repo.      |

Additional properties are permitted **after** the four required ones, and the
drawer is deliberately extensible: a `:narrowed:` date, a `:class:`, or a
`:superseded_by:` is more useful in the drawer than buried in prose. Required
properties may not be reordered, renamed, or omitted.

The names are the Markdown header rows' names in org property spelling —
`Observed in` becomes `:observed_in:`, following the sibling's snake_case
(`:next_steps:`, `:current_milestone:`, `:depends_on:`). Measured at
`3ebbf93ae8`, all 52 live Markdown files carry all four rows in exactly this
order, so the migration is a mechanical rename rather than a content change.

> [!NOTE]
> A count inherited from research needed correcting here.
> `docs/research/Beads-Issue-Tracker-Comparison.md` § "Measured findings about
> Agent Harbor's own corpus" reports "Seven files add ad-hoc extra rows
> (`Step`, `Narrowed`, `Key`, `Launch`, `Class`, `Holder of the handle`)".
> Re-measured against the header table only — the rows before the first `##` —
> the number is **2**, and both are `Narrowed`. `Step`, `Key`, `Launch`, `Class`
> and `Holder of the handle` are **column headers of evidence tables in the
> body**, not header-table rows, in e.g.
> issue `2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target`
> (line 18; fixed in `4989e26d95`)
> and
> `issues/2026-10-06-a-sessions-fork-capability-does-not-reach-every-launch-path.org:22`.
> The header table's adherence is therefore stronger than the research reported,
> and the drawer inherits that adherence.

### Required sections

Top-level `*` headings, in this order:

| Section                 | Required                 | Content                                                                                                                      |
| ----------------------- | ------------------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| `* Issue`               | always                   | The property drawer. No prose.                                                                                               |
| `* Observed`            | always                   | What actually happened, with output quoted verbatim.                                                                         |
| `* Expected`            | always                   | What should have happened, citing the document that says so, or beginning `Not specified. Proposed:`. In `filed`, see below. |
| `* Evidence`            | always                   | The command or file that produced the observation. Inferred claims are labelled as such.                                     |
| `* Suggested direction` | optional                 | A view on the fix and its trade-off. The heading is exactly `* Suggested direction`.                                         |
| `* Related`             | always; may read `None.` | Other issues, plans or specifications this touches.                                                                          |
| `* Confirmation`        | in `provisional`         | What would demonstrate the finding, and, once a test has, the record of it (§ "The provisional state").                      |

- **Section order is the table's order.** Unlisted sections are permitted after
  `* Related`.
- **`* Confirmation` follows `* Related`**, where a section the base rule set
  does not list is already admitted. A record promoted from `provisional` keeps
  the section, because it then holds the evidence that the defect was
  demonstrated.
- **`* Suggested direction` carries no parenthetical.** The Markdown guide's
  template renders the heading as `## Suggested direction (optional)`, and 18 of
  52 live files copied that parenthetical into the artifact. `(optional)` is an
  instruction to the author about the section, not part of its name; a heading
  that carries it is invalid. The migration must strip it rather than carry it
  across.
- **An absent optional section is absent, not stubbed.** Do not write a
  `* Suggested direction` heading with nothing under it.

Measured at `3ebbf93ae8`: 8 of 52 files have no `## Evidence` section, though
the guide's template lists it unconditionally; 18 of 52 carry `(optional)` in
the heading. Both are checked as of M1 of
`milestones/2026-10-07-agentic-issue-tracking.milestones.org`, and both now
**fail** rather than warn, because the conversion cleared both backlogs to zero
(§ "Posture").

## The `:status:` Vocabulary

**Issues carry `:status:` — the same property name and the same shape as a
milestone's**, so there is one thing for a reader to learn. The values differ,
because the lifecycles differ; the mechanism does not.

| Artifact  | `:status:` values                                                                     |
| --------- | ------------------------------------------------------------------------------------- |
| Milestone | `planned`, `in_progress`, `partially_completed`, `completed`, `blocked`, `superseded` |
| **Issue** | **`filed`, `provisional`, `open`, `in_progress`**                                     |

Note the deliberate overlap: `in_progress` means the same thing in both, in the
same spelling. And note the deliberate absence: an issue has **no terminal
value**, where a milestone has three. That is not an oversight — see
§ "Closure Is Deletion".

**There is no vocabulary today.** Measured at `3ebbf93ae8` over all 52 live
Markdown files, the leading token of the `Status` cell is:

| Leading token | Count | Admissible under this spec                             |
| ------------- | ----- | ------------------------------------------------------ |
| `open`        | 48    | yes                                                    |
| `in-progress` | 2     | renamed to `in_progress` by the migration              |
| `fixed`       | 2     | **no** — closure is deletion (§ "Closure Is Deletion") |

The Markdown guide offers only `open / in-progress (with a pointer to the branch
or plan)` and the cell is otherwise free prose: the longest `Status` cell in the
corpus runs **43 words**
(`issues/2026-10-06-a-sessions-fork-capability-does-not-reach-every-launch-path.org`).
`platform/issues/` holds one file and its `Status` reads `fixed 2026-10-01`, a
third instance of the forbidden value.

### The states

The vocabulary is closed. Four values, in lifecycle order:

| Value         | Meaning                                                                                                                      | `* Expected`                            | Confirmable |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- | ----------- |
| `filed`       | Filed on discovery; **not yet investigated**. Nobody has established that the expectation is grounded.                       | May read `Not yet investigated.`        | **no**      |
| `provisional` | Investigated **by reading**; **not demonstrated**. The expectation is grounded, and nobody has watched the defect happen.    | Grounded, or `Not specified. Proposed:` | **no**      |
| `open`        | Investigated and demonstrated. The expectation is grounded in a cited document, or explicitly declared unspecified. Unowned. | Grounded, or `Not specified. Proposed:` | yes         |
| `in_progress` | Someone is working on the fix. The qualifier **must** carry a pointer to the branch, plan, or milestone.                     | Grounded, as `open`                     | yes         |

`filed` is first in the ordering because it is the state immediate filing
produces. An agent that discovers something while doing other work files the
record **before** investigating, so the finding cannot be lost if the session
dies; the artifact at that moment is honest about being uninvestigated.

**No terminal value exists.** `fixed`, `invalid`, `wont_fix`, `duplicate` and
`closed` are not `:status:` values, because an issue in any of those conditions
has no file.

### The provisional state

`open` says that someone watched the defect happen: `* Observed` quotes the
output of a run, or a test fails for the stated reason. A finding recorded from
reading specifications or code has quotes and reasoning and no such
observation. `provisional` is the state that says so on the record's face, so
that a reader, a status report and a fix session can each tell a demonstrated
defect from a suspected one with a property read.

A `provisional` record differs from an `open` one in three places:

- **`:status:`** is `provisional`. The qualifier says what the record waits on,
  in one of two conventional forms:
  - `provisional (confirming: <pointer>, <date>)` while someone is writing the
    test that would demonstrate the finding. The date is when the claim was
    made, so that a claim nobody is working on can be seen and released.
    `in_progress` stays reserved for the fix.
  - `provisional (awaiting decision)` when no test can be written until the
    owner chooses between the answers the record lists. Such a record states
    its question under `* Decision needed`, placed after `* Confirmation`.
- **`* Confirmation`** is required, after `* Related`, and non-empty. Before a
  test exists it says what would demonstrate the finding. Once a test fails for
  the stated reason it records the test's location, the commit it ran at, the
  command, the platform, the failing output and what the test does not cover,
  and the record moves to `open`. Where the test could not be committed to the
  owning repository, the section carries it as a patch, in a source block, with
  the commit the patch applies to.
- **Three optional properties** are conventional after the required four:
  `:kind:`, `:severity:` and `:source:`. Their values are the guide's
  ([`Provisional-Issues.md`](../guides/Provisional-Issues.md) § "Writing a
  provisional issue"); this specification only reserves the names.

What counts as a demonstration, and which findings have none to offer, is
judgement and lives in that guide. That a `provisional` record carries a
non-empty `* Confirmation` is checkable and lives here.

### The qualifier

The property value is `<value>` or `<value> <qualifier>`. The value is the first
whitespace-delimited token. The qualifier is free prose, and it is where
narrowing, re-verification dates, and the `in_progress` pointer go.

**The qualifier has a length bound: 30 words.** A qualifier longer than that is
a body section wearing a property — the 43-word case in the corpus is three
sentences of re-verification history, which belongs under `* Evidence` or in a
`:narrowed:` property. The bound is a format rule and a linter can enforce it;
what the qualifier should _say_ is the guide's business.

A property drawer is one line per property, so a qualifier must not contain a
newline. That is a second, structural reason for the bound.

### Transitions

- `filed` → `open`: the investigation completed, `* Expected` is now grounded,
  and the observation was measured. **This is the transition that makes the
  finding confirmable.**
- `filed` → `provisional`: the investigation completed and `* Expected` is
  grounded, but the observation is a reading and nothing was run. A review may
  also create a record directly in this state.
- `filed` → _deleted_: the investigation concluded the behaviour is conformant,
  already planned, or not a defect. The closure obligations in § "Closure Is Deletion" apply in full — a `filed` record closing as `invalid` still owes
  the specification clarification.
- `provisional` → `open`: a test built to make the claimed failure happen fails
  for the stated reason, and `* Confirmation` records it. **This transition
  makes the finding confirmable too.** A session that confirms a finding and
  goes on to fix it may write `in_progress` in the same commit: the record has
  passed through `open`, and `* Confirmation` shows that it did.
- `provisional` → _deleted_: the finding could not be demonstrated, duplicates
  another record, or is declined. The closure obligations apply in full.
- `open` ↔ `in_progress`: work started or stopped.
- `open` or `in_progress` → _deleted_: closure.

There is no transition **back** to `filed` or to `provisional`. A record that
was investigated and is now in doubt is `open` with a qualifier saying so.

## Closure Is Deletion

> **Closing an issue is deleting its file.** `issues/` holds open issues only. A
> resolved issue describes a reality that no longer exists; left in place it
> pollutes every search and misleads the next reader into thinking the defect is
> live. Git history is the archive — the filename carries the date and the closing
> commit names the file.

— `ah-lib/guides/Recording-Issues.md` § "Rules"

Two format consequences follow, and both are this document's business rather than
the guide's:

**There is no terminal `:status:` value.** The vocabulary above is complete, and
a file whose `:status:` token is a closure reason is invalid by construction. 2 of 52
live files and the single `platform/issues/` file violate this today.

**The closure reason is an obligation discharged outside the issue.** Because the
record goes away, knowledge that must outlive it has to be written somewhere
else _before_ the delete. The reason determines where:

| Closing as                                 | The durable artifact outside the issue                                                         |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------- |
| **fixed**                                  | The fixing commit, which names the deleted file.                                               |
| **invalid** (behaviour was conformant)     | A clarified specification, if the specification could be misread the way the filer misread it. |
| **wont-fix** (a decision not to change it) | The limitation or non-goal, recorded in the document that owns the behaviour.                  |

A decision living only in a deleted issue gets re-filed, which is the mechanical
reason this is an obligation rather than a note. The obligation is on the format
side — it is a statement about where the artifact must be, not about how to
decide — while _judging_ which reason applies is the guide's.

**What the deletion buys.** Every grep over `issues/` is automatically a grep
over live defects, with no status filter and no stale rows. That is why the
vocabulary above needs no `closed` token, and it is the property a reader relies
on when they stumble on a file: they do not also have to evaluate whether it is
still true.

## What Makes an Artifact Valid for `issue.confirmed`

`specs/Agent-Notification-Channel.md` § "An issue was confirmed" admits a
notification only against a durable artifact:

> The event is admitted only when it names a **durable artifact the substrate
> can check exists**

### What the check is today

A non-emptiness test. Verified at
`crates/ah-notification-routing/src/agent_session_producers.rs:1227`, inside
`artifact_is_present`:

```rust
match artifact {
    ConfirmedArtifact::IssueFile { .. } => {
        if contents.trim().is_empty() {
            return Err(ConfirmationRefusal::EmptyArtifact {
                path: path.to_path_buf(),
            });
        }
        Ok(())
    }
```

So **any non-empty file under `issues/` is a valid `issue.confirmed` artifact
today** — a file containing the single character `x` passes. State this plainly
rather than inferring strength the code does not have.

That bar is nevertheless load-bearing, and the channel says why when it
contrasts the weaker milestones arm:

> an issue file is a file that exists only because a defect was filed, while an
> executive summary is a field that is always populated.

— `specs/Agent-Notification-Channel.md` § "An issue was confirmed"

The argument is about what an issue file _is_ — which is a claim about the
format. With no normative format the claim had nowhere to rest. **This is what
the org format changes**: the drawer is checkable, so the bar becomes
structural.

### The structural bar

A **conformant issue artifact** is one for which all of the following hold.
Every clause is decidable from the file's bytes plus, for clause 2, the
workspace's repository set.

1. **Name.** The basename matches `YYYY-MM-DD-<kebab-case-slug>.org` and
   resolves inside the owning repository's `issues/` with no path separator and
   no `..`.
2. **Ownership.** The first token of `:observed_in:` resolves to the repository
   whose `issues/` the file is in (§ "Repository Ownership").
3. **Title.** The file's first non-blank line is a `#+TITLE:` line with a
   non-empty value.
4. **Drawer.** Exactly one `* Issue` section exists, and it carries a
   `:PROPERTIES:` … `:END:` drawer. No `#+PROPERTY:` line appears anywhere
   outside a code block.
5. **Required properties.** `:status:`, `:recorded:`, `:observed_in:` and
   `:area:` are all present, in that order, each with a non-empty value.
6. **Status value.** `:status:`'s first token is one of `filed`, `provisional`,
   `open`, `in_progress`. Its qualifier, if any, is at most 30 words and
   contains no newline. A `provisional` record also carries a non-empty
   `* Confirmation` section after `* Related`.
7. **Date agreement.** `:recorded:` parses as a date and equals the filename's
   date.
8. **Required sections.** `* Observed`, `* Expected`, `* Evidence` and
   `* Related` are all present as top-level headings, each with non-empty
   content, in the specified order. A `* Suggested direction` heading, if
   present, is spelled exactly that and is non-empty.

A **confirmable** artifact is a conformant one whose `:status:` token is `open`
or `in_progress`.

Each clause maps to one refusal, and each refusal names the path and the clause
it failed — the shape `ConfirmationRefusal` already uses.
`ConfirmationRefusal::EmptyArtifact` keeps its present meaning as the degenerate
case of clause 3.

**`ah agent issue confirmed` refuses a `filed` artifact.** With the drawer
specified, this is a **property check** rather than prose parsing: read
`:status:`, compare its first token. A `filed` record says on its face that
nobody has established the expectation is grounded, and interrupting a parent
with an uninvestigated finding is exactly the spam the channel's bar exists to
prevent. The refusal names the path and the `:status:` value it read.
**Completing the investigation — the `filed` → `open` transition — is what
makes a finding confirmable**, which puts the cost of the interruption on the
agent that wants to raise it.

**It refuses a `provisional` artifact for the same reason, one step later.** A
`provisional` record says on its face that nobody has watched the defect
happen. Telling a parent that an issue is confirmed while the record says it is
not would make the event mean less than its name. The `provisional` → `open`
transition, which a failing test earns, is what makes it confirmable.

The symmetry holds: `ah agent issue withdrawn` is the same check read backwards,
admitted exactly when the substrate can no longer see the artifact, because
closing an issue is deleting its file.

> [!NOTE]
> Clauses 1–8 and the `filed` refusal are **NOT IMPLEMENTED**. Only clause 3's
> degenerate case (non-emptiness) is checked today. See § "Planned changes".

## What Stays in the Guide

The division is one rule: **this specification governs what a conformant
artifact looks like; the guide governs the decision to produce one.** Anything a
program can check belongs here. Anything that requires judgement about whether a
finding is a defect belongs there.

| Belongs here (checkable)                                      | Belongs in the guide (judgement)                                                |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| Filename pattern and date semantics                           | Whether this finding deserves a file at all                                     |
| Required properties and their order                           | How to phrase a defect as a proposition                                         |
| The `:status:` vocabulary and its transitions                 | What the `in_progress` pointer should point at                                  |
| That a `provisional` record carries `* Confirmation`          | What counts as a test that demonstrates the finding                             |
| Required sections and their order                             | What makes an `* Expected` citation actually ground the expectation             |
| That a closure reason obligates an artifact outside the issue | Which closure reason applies, and how to clarify the misreadable specification  |
| That `Observed in` names the owning repository                | Which repository owns a defect whose blame is genuinely unclear                 |
| That the file resolves inside `issues/`                       | Searching before filing, and the archive commands that make the search possible |

### What the substrate relies on that exists only in the guide

Named explicitly, because each is a dependency on a document that declares
itself replaceable. `ah-lib/guides/Recording-Issues.md` ends:

> Where a project has its own policy, that policy wins.

and `specs/Agentic-Issue-Tracking.md` § "The follow-house-guide state" lets a
workspace point the filing process at a different document entirely. So these
are dependencies on text that can legitimately be swapped out:

- **"Closing an issue is deleting its file."** Relied on by
  `specs/Agent-Notification-Channel.md` § "An issue was confirmed", normatively,
  to justify that a withdrawal is admissible at all. **Resolved by this
  specification** — § "Closure Is Deletion" states it, and the notification spec
  should cite this document.
- **"A file under `issues/` means a defect was filed."** Relied on by the same
  section's argument for why the issue arm is stronger than the milestones arm.
  It is a property of the format and there was no format spec. **Resolved by
  this specification.**
- **Search before filing.** Relied on by
  `specs/Agentic-Issue-Tracking.md` § "Classifying an intercepted TODO", where
  the classifying fork must search before it files. It is judgement about
  duplicates and no artifact property can encode it. **Unresolved, and
  intentionally so**: a house guide that drops the rule degrades
  duplicate-avoidance, and nothing can check that.
- **Ground the expectation in a specification.** Relied on by nothing
  mechanically; it is the admission rule that separates a defect from conformant
  behaviour someone disliked. **Unresolved by design.** This specification can
  require that `* Expected` exists and is non-empty; it cannot require that the
  citation decides the question.
- **Push immediately** — an issue is recorded when it is on the mainline branch,
  not when it is in a working tree. Relied on by
  § "The Repository Policy", whose claim-by-edit-and-push depends on the window
  being short, and by nothing mechanical: `issue.confirmed` verifies against the
  working tree. **Partly resolved**: the obligation is now stated as repository
  policy here rather than only as guide advice, but a conformant artifact in an
  unpushed working tree is still confirmable, and nothing bounds how long it
  stays unpushed.

## Linting

**This is the payoff of § "Why the data-format property is load-bearing", and it
is why the format decision and the beads comparison's strongest missing-command
gap are one piece of work.** `ah lint` already parses property drawers,
enforces a `:status:` vocabulary, and validates paths and dates over
`.milestones.org`. An issue file is the same kind of document, so the rules
below run through machinery that exists.

`ah lint` today discovers files by suffix. Its own help says which:

```text
Lint AH-specific files (.milestones.org, .status.org, .plan.org)
```

An issue file is a bare `.org` under `issues/`, so adding it is a **directory
restriction** rather than a suffix — `.org` alone would also match every
milestones, plan and status file. **IMPLEMENTED** by M1 of
`milestones/2026-10-07-agentic-issue-tracking.milestones.org`: the three
dispatch sites now read one function, `ah_lint_kind`
(`crates/ah-cli/src/lint.rs`), and the rule set is `rules::lint_issue`. Over the
converted corpus: 42 files, **0 errors and 3 warnings** — the three records
whose `:observed_in:` names `platform`, which is the only rule left advisory
(§ "Posture").

Discovery prunes `.direnv` along with `node_modules`, `target`, `vendor` and
`.yarn`, and the reason is this rule set. `.direnv/flake-inputs/*` are symlinks
into the Nix store, and one of this repository's own flake inputs is a source
snapshot of this repository carrying a **pre-migration** `issues/` corpus. A
directory-restricted rule set therefore started reporting 47 errors about files
in a read-only build cache, which is the vendored-`issues/` case the prune list
exists for arriving under a name that was not on it. Pruning is discovery's
business and not the dispatch predicate's: a predicate that rejected any path
with one of those names among its ancestors would make a checkout living under
a directory called `target` lint nothing at all.

### The initial rule set

These are the rules this specification requires, and they are not chosen
abstractly: **every one of them is a defect measured in the live corpus.** The
counts are the research's, re-measured at `3ebbf93ae8` over the 52 Markdown
files, and they are the counts that chose each rule rather than the counts
today — the conversion cleared most of them, and § "Posture" carries the
re-measurement and what it changed. The last column is the point — each is a
rule a linter over a data format can enforce, and none is a rule prose can.

| Rule                                                     | Violations today    | Why prose could not enforce it                                                                                            |
| -------------------------------------------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `:status:` value is in the closed vocabulary             | **2 of 52**         | The guide forbids `fixed` in prose, under § "Rules". Two files carry it anyway, plus one in `platform/issues/`.           |
| `:status:` qualifier is at most 30 words, one line       | **1 of 52**         | A free-prose cell has no bound. The longest runs 43 words; a drawer line cannot hold its newlines at all.                 |
| `* Evidence` is present and non-empty                    | **8 of 52**         | The template lists it unconditionally and nothing reads the template.                                                     |
| `* Suggested direction` carries no `(optional)`          | **18 of 52**        | The parenthetical is an instruction to the author that 18 authors copied into the artifact. A rule catches occurrence #1. |
| The four required properties are present and ordered     | **0 of 52**         | Adherence is already perfect; the rule is what keeps it so. Measuring it is how we know the migration is mechanical.      |
| `:observed_in:` names the owning repository              | **5 of 52**         | The rule is written down, the destination exists, and nothing resolves it (§ "Repository Ownership").                     |
| `:recorded:` is a valid date equal to the filename's     | 0 of 52             | Two independent copies of one fact drift silently.                                                                        |
| Properties use `:PROPERTIES:` drawers, not `#+PROPERTY:` | n/a (pre-migration) | Inherited from [`Milestones-Files.md`](Milestones-Files.md) § "Property Syntax Validation", which already enforces it.    |

`:area:` path existence is **opt-in**, under `--check-paths`, for the reason the
sibling spec makes the equivalent check opt-in: the pre-commit hook must stay
fast and must not fail on a path a record legitimately names ahead of time.

### Rule families, mirroring the sibling

The groupings are [`Milestones-Files.md`](Milestones-Files.md) § "Validation
Rules"'s groupings, because the two artifacts now share a property syntax and a
reader who knows one should not have to learn a second taxonomy:

- **Property syntax validation.** All properties use `:PROPERTIES:` drawers, not
  `#+PROPERTY:` lines; the drawer is in a `* Issue` section; no `#+PROPERTY:`
  line appears outside a code block.
- **Structure validation.** A `#+TITLE:` line; exactly one `* Issue` section
  with the four required properties in order; `* Observed`, `* Expected`,
  `* Evidence` and `* Related` present and non-empty; no section outside the
  allowed set before `* Related`.
- **Property validation.** `:status:` uses a value from the closed vocabulary
  with a qualifier within bounds; `:recorded:` is a valid date equal to the
  filename's; `:area:` paths exist (opt-in).
- **Naming validation.** The basename matches
  `YYYY-MM-DD-<kebab-case-slug>.org`.

### Posture

**Advisory where the corpus is already wrong, failing where it is not.** The
research notes that `bd doctor --check conventions` is "Advisory only - warns,
never blocks", and judged that "_advisory only_ is the right posture". It is the
right posture for a rule with a backlog: a cleanup is not a reason to block a
commit about something else. A rule at **zero violations** has no backlog, so it
fails, and failing is what keeps it at zero.

**The posture is a function of the measured corpus, so it is re-read whenever
the corpus moves.** It moved. The three rules this section originally chose
advisory for were measured over 52 Markdown files; `3b69f3f651` converted the
corpus and the closures since brought it to 42 `.org` files. Re-measured there:

| Rule                                            | Then (52 `.md`) | Now (42 `.org`) | Posture     |
| ----------------------------------------------- | --------------- | --------------- | ----------- |
| `* Evidence` is present and non-empty           | 8               | **0**           | **failing** |
| `* Suggested direction` carries no `(optional)` | 18              | **0**           | **failing** |
| `:observed_in:` names the owning repository     | 5               | **3**           | advisory    |

So `:observed_in:` ownership is the **only** rule with a live backlog and the
only one that warns. Its three are a real backlog rather than a number an
implementation chose: the destination is `platform/issues/`, inside a submodule,
so closing them is a change to another repository.

The two that moved to failing did so by this section's own argument, and the
argument is worth spelling out because the alternative is the quiet one. A rule
at zero that only warns exits zero, so the next record that omits `* Evidence`
or copies the parenthetical out of a stale template lands with nothing blocking
it, and the measured zero silently stops being zero — which is exactly the
regression "failing is what keeps them at zero" names. Promoting them costs
nothing today, precisely because there is nothing to clean up.

The `deprecated-format` marker on a `.md` under `issues/` is advisory too, and
it is not an exception: it reports that a file has not been **converted**, not
that the record is non-conformant. The Markdown-era rules themselves carry the
same posture as their org counterparts, because the posture belongs to the rule
and not to the spelling of the format.

## Example

```org
#+TITLE: A session launched by the daemon has no fork capability, so a fork cannot fork again

* Issue
  :PROPERTIES:
  :status: open (narrowed 2026-10-06; the original, wider claim was a fixture artefact)
  :recorded: 2026-10-06
  :observed_in: agent-harbor @ 91996f7691
  :area: crates/ah-cli/src/session_fork.rs, crates/ah-cli/src/agent_launchers.rs
  :narrowed: 2026-10-06
  :END:

* Observed

  M10 gives a launched agent an in-session fork capability. The capability
  reaches the agent on every path a launcher starts, and on no path the daemon
  starts. [Exact output, quoted.]

* Expected

  What should have happened, citing the specification that says so. If nothing
  does, begin with "Not specified. Proposed:".

* Evidence

  The command or file that produced the observation, so someone else can
  reproduce it. If a claim is inferred rather than measured, say so.

* Suggested direction

  A view on the fix and its trade-off.

* Related

  Other issues, plans or specifications this touches.
```

A record in the `filed` state differs in exactly two places — the property:

```org
  :status: filed
```

and the section:

```org
* Expected

  Not yet investigated.
```

A record in the `provisional` state is investigated, so `* Expected` is
grounded. It differs in the drawer and in one added section:

```org
  :status: provisional
  :recorded: 2026-11-12
  :observed_in: agent-harbor @ 91996f7691
  :area: specs/Session-Forking.md
  :kind: divergence
  :severity: medium
  :source: specification review, 2026-11-11
```

```org
* Related

  None.

* Confirmation

  Not yet confirmed. What would demonstrate it: an integration test in
  `crates/ah-cli` that forks a daemon-launched session and asserts the fork can
  fork again. It fails today with the refusal quoted under `* Observed`.
```

## Cross-References

- [`ah-lib/guides/Recording-Issues.md`](../guides/Recording-Issues.md) — the
  method: searching before filing, grounding an expectation, and the archive
  commands.
- [`ah-lib/guides/Provisional-Issues.md`](../guides/Provisional-Issues.md) — the
  method for a finding recorded from reading: the test that confirms it, and
  how that test becomes the regression test.
- [`specs/Agentic-Issue-Tracking.md`](../../specs/Agentic-Issue-Tracking.md) —
  the process and command surface that produce these files.
- [`specs/Agent-Notification-Channel.md`](../../specs/Agent-Notification-Channel.md)
  § "An issue was confirmed" — the consumer of this format.
- [`Milestones-Files.md`](Milestones-Files.md) — the sibling format spec; an
  issue is for what has no home in a milestone yet.
- [`docs/research/Beads-Issue-Tracker-Comparison.md`](../../docs/research/Beads-Issue-Tracker-Comparison.md)
  — the comparison against `beads` that produced the corpus measurements, dated
  2026-10-07.

## Planned Changes

### ☑ Migrate `issues/` from Markdown to org

**Done**, by commit `3b69f3f651` ("refactor(issues): the corpus becomes org
files"). Measured at `3ebbf93ae8`, `issues/` held **52 `.md` files and zero
`.org`**, plus one `.md` in `platform/issues/`; re-measured while M1 was
implemented, `issues/` holds **42 `.org` files and zero `.md`**, and
`platform/issues/` still holds its one `.md`. The drop from 52 to 42 is
closures, not conversion losses. The conversion was deliberately separated from
the change that defined what it converted to, which is why this section
describes it rather than performing it.

**What converts, mechanically.** Every live file already has the shape the
conversion needs — 52 of 52 carry all four header rows in the specified order
— so the transformation is:

| From (Markdown)                       | To (org)                                   |
| ------------------------------------- | ------------------------------------------ |
| `# <title>`                           | `#+TITLE: <title>`                         |
| the four-row header table             | a `* Issue` section with a property drawer |
| `\| Status \| <value> \|`             | `:status: <value>`                         |
| `\| Recorded \| <date> \|`            | `:recorded: <date>`                        |
| `\| Observed in \| <repo> @ <sha> \|` | `:observed_in: <repo> @ <sha>`             |
| `\| Area \| <paths> \|`               | `:area: <paths>`                           |
| an extra header row `\| Narrowed \|`  | `:narrowed:` (2 files)                     |
| `## <Section>`                        | `* <Section>`                              |
| the `.md` extension                   | `.org`                                     |

**What does not convert mechanically, and must be decided per file:**

- **The two `in-progress` values become `in_progress`.** A rename, but it
  changes the token a grep matches, so any script or habit searching for
  `in-progress` has to move with it.
- **The two `fixed` values have no target.** `fixed` is not in the vocabulary.
  Each file is either closed (delete it, discharging the closure obligation in
  § "Closure Is Deletion") or not actually fixed (restate as `open` or
  `in_progress`). The one `fixed` file in `platform/issues/` is the same
  decision. A converter must refuse these rather than inventing a value.
- **The 18 `## Suggested direction (optional)` headings lose the
  parenthetical.** Carrying it across would migrate the defect.
- **The 8 files with no `## Evidence` section gain an empty one, or are
  fixed.** An empty required section fails clause 8 of § "The structural bar",
  so the conversion surfaces them rather than hiding them. Adding the heading
  with a placeholder trades one lint failure for another, which is the right
  trade only if the placeholder says what is missing.
- **The one 43-word `Status` qualifier must be split.** A property drawer is one
  line per property, so the qualifier cannot carry the newlines it currently
  reads as, and it exceeds the 30-word bound.

**Whether `.md` is accepted during the migration.** **Accepted, and marked.**
Rejecting outright would make every unconverted file unconfirmable the moment
the structural bar lands, which turns a format change into 52 silent losses of
`issue.confirmed`. So:

1. **During the migration**, a `.md` file under `issues/` is resolved and
   confirmable, checked against the Markdown-era rules (title, four header rows
   in order, the same `:status:` vocabulary read from the `Status` cell, the
   same required sections as `##` headings). `ah lint` reports it as
   **deprecated-format**, advisory rather than failing, naming the conversion.
2. **After the migration**, a `.md` under `issues/` is **rejected**. A format
   with two spellings is two formats, and the dual-read path is the thing most
   likely to outlive its reason.
3. The switch is a single rule change, not a per-file flag, so there is no
   configuration to forget to flip.

**What "after the migration" means, stated so the rule is decidable.** An
earlier wording said "when `issues/` holds no `.md`", and that condition is
vacuous: counted with the file under test included, a `.md` is always evidence
that its own directory holds one, so every `.md` supplies its own exemption and
the rejection can never fire. The condition is therefore the state of the
**directory around the file**, which is a question the directory can answer:

| The directory holds                          | The `.md` is                         | Because                                                                           |
| -------------------------------------------- | ------------------------------------ | --------------------------------------------------------------------------------- |
| another `.md` beside it                      | accepted, reported deprecated-format | the migration is in flight, and this is one of the files it has not reached       |
| no `.org` issue at all                       | accepted, reported deprecated-format | the corpus has not been converted; `platform/issues/`'s single file is this case  |
| at least one `.org` issue and no other `.md` | **rejected**                         | the corpus around it is converted, so this is a regression rather than a leftover |

All three are read off the directory, none is a flag anybody can forget to
flip, and the third is the only one that fails. `ah lint`'s
`markdown_window_is_open` is this table.

**What `Recording-Issues.md` must say afterwards.** The guide carries the
Markdown template inline — the fenced block under § "One file per issue" — and
it is the document agents actually read before filing. After the migration it
must:

- carry the **org** template, not the Markdown one;
- name the file `issues/YYYY-MM-DD-<slug>.org`;
- describe the four properties rather than four table rows;
- state the `:status:` vocabulary, or defer to this document for it — the
  guide's present `open / in-progress (with a pointer to the branch or plan)` is
  where the missing vocabulary came from;
- drop `(optional)` from the `Suggested direction` heading in the template,
  which is the source of the 18 copied parentheticals;
- keep every judgement rule unchanged. Searching before filing, grounding the
  expectation, and the git-history archive commands are unaffected by the
  format, and the archive commands still work — `git log -S` and
  `git log --diff-filter=D -- issues/` are extension-agnostic.

**Code that reads the extension or the directory and must move with it:**

| Site                                                                                       | What it does                                                | What the migration needs                                                                                                                                                                                                |
| ------------------------------------------------------------------------------------------ | ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ISSUES_DIR` (`crates/ah-notification-routing/src/agent_session_producers.rs:803`)         | `pub const ISSUES_DIR: &str = "issues";`, joined at `:1197` | Unchanged — the directory does not move. Named here because it is the other half of resolution.                                                                                                                         |
| `ConfirmedArtifact::IssueFile` arm (`agent_session_producers.rs:1227`)                     | the non-emptiness check                                     | Replaced by § "The structural bar", with a Markdown-era branch for the migration window.                                                                                                                                |
| `ah agent issue show`'s inference (`crates/ah-cli/src/agent/issue.rs:485`, `:555`–`:583`)  | `.md` ⇒ issue, `.org` ⇒ milestones file, `.json` ⇒ report   | The selectors of § "Resolving a bare name in `show`", defaulting to `--issue`.                                                                                                                                          |
| its refusal message (`crates/ah-cli/src/agent/issue.rs:582`)                               | names the three extensions                                  | Rewritten; it is the one place a caller learns how a name resolves.                                                                                                                                                     |
| `the_extension_chooses_the_directory_the_name_is_resolved_in` (`:630`)                     | asserted the present mapping                                | **Done**: renamed to `test_the_selector_chooses_the_directory_and_issue_is_the_default`, which asserts that the selector chooses the directory and `--issue` is the default.                                            |
| the `follow_up` payload (`specs/Agent-Notification-Channel.md` § "An issue was confirmed") | `"ah agent issue show 2026-10-03-the-defect.md"`            | The extension changes, and the selector is added. **The spec's JSON example is accurate today and should change with the migration, not before.**                                                                       |
| `correlation_id` (same section)                                                            | `"issue_file:2026-10-03-the-defect.md"`                     | Changes with the filename. A file converted mid-flight gets a **new** correlation id, so a standing confirmation does not refresh in place — it appears as a second line. Convert before confirming, or withdraw first. |

### ☐ Structural `issue.confirmed` verification

Raise `artifact_is_present`'s issue arm
(`crates/ah-notification-routing/src/agent_session_producers.rs:1227`) from
`contents.trim().is_empty()` to clauses 1–8 of § "The structural bar". The
refusal variants mirror the existing shape: each clause names the path and the
rule it failed.

### ☐ Refuse a `filed` artifact

`ah agent issue confirmed` refuses an artifact whose `:status:` token is
`filed`, naming the token it read and the transition that would make it
confirmable. With the drawer specified this is a property read, not prose
parsing, so it depends on the item above only for the drawer parser.

### ☐ The `provisional` state

§ "The provisional state" is specified and not implemented. Three sites move
with it:

- **The linter's vocabulary.** `ISSUE_STATUS_VALUES`
  (`crates/ah-cli/src/lint/rules.rs`) gains `provisional` between `filed` and
  `open`. Until it does, `ah lint issues/` reports a `provisional` record's
  status as outside the vocabulary.
- **A rule for the section.** A record whose `:status:` token is `provisional`
  carries a non-empty `* Confirmation` after `* Related`. The rule has no
  backlog, so by § "Posture" it fails rather than warns. The section's position
  needs no change to the order rule, which already admits an unlisted section
  after `* Related`.
- **The confirmation refusal.** `ah agent issue confirmed` refuses a
  `provisional` artifact as it refuses a `filed` one, naming the token it read
  and the transition that would make the record confirmable.

`ah agent issue new` takes `--status provisional` with the rest of its surface
([`specs/Agentic-Issue-Tracking.md`](../../specs/Agentic-Issue-Tracking.md)
§ "`ah agent issue new`").

### ☑ `ah lint` over `issues/`

A directory-restricted conformance check, as § "Linting" describes — a
directory restriction rather than a suffix, because `.org` alone also matches
every milestones, plan and status file. Its first run over the converted corpus
reported **0 errors and 3 warnings** over 42 files: the conversion had already
cleared the `fixed` statuses, the 43-word qualifier, the missing `* Evidence`
sections and the copied parentheticals, and what remains is the three records
whose `:observed_in:` names `platform` (§ "Repository Ownership" rule 2), whose
destination is a submodule. The two rules whose backlog the conversion emptied
**fail**, by § "Posture"'s own rule; the implementing milestone's plan had named
them as warnings, which was the posture measured against the corpus the
specification was written over rather than the corpus that exists.

### ☑ `show`'s selector flags

`--issue` / `--milestone` / `--report` on `ah agent issue show`, as an
`ArgGroup` matching the one `confirmed` declares
(`crates/ah-cli/src/agent/issue.rs:153`), non-required and defaulting to
`--issue`. See § "Resolving a bare name in `show`".
