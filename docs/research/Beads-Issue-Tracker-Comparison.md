# Beads (`bd`) vs. Agent Harbor Issue Tracking

<!-- cspell:words beads Dolt JSONL Jaccard gascity steveyegge gastownhall undefer supersedes -->

Status: RESEARCH — a capability-by-capability comparison of the **beads** (`bd`)
agentic issue tracker against Agent Harbor's issue and milestone surfaces.
The beads side was read on **2026-10-07** from beads' own generated
documentation (docs site **1.3.0**; npm `@beads/bd` **1.3.1**, published
2026-10-01); `bd` was never installed or run. The Agent Harbor side was measured
against commit **`2ed9b3809c`** by running the shipped `ah` binary and counting
the live `issues/` corpus.

> [!IMPORTANT]
> **Re-run this comparison after every beads version bump.** Every beads claim
> below is pinned to documentation fetched on 2026-10-07 at 1.3.0/1.3.1. beads
> is moving quickly — its CLI reference already covered 108 top-level commands
> at that reading — so a row that says "beads has no equivalent" is a statement
> about 2026-10-07 and nothing later. The Agent Harbor counts are pinned to
> `2ed9b3809c` and are equally perishable.

## Scope and provenance

**How the beads side was obtained.** Web fetches on 2026-10-07 of
`github.com/steveyegge/beads@main`'s `README.md` (via `raw.githubusercontent.com`)
and of the documentation site `beads.gascity.com` — specifically
`cli-reference/index.md` and its per-command pages, `core-concepts/issues.md`,
`multi-agent/routing.md`, `workflows/gates.md`, and `reference/faq.md`. The CLI
reference is machine-generated from the binary's own help, which the page states:

> Generated from `bd help --docs-root`.
>
> This reference covers all 108 live top-level `bd` commands.

— `https://beads.gascity.com/cli-reference/index.md`, fetched 2026-10-07

So the flags and help strings quoted here are `bd`'s own text rather than
paraphrase. Behaviour, exit codes and output shapes were **not** observed.

**How the Agent Harbor side was obtained.** `--help` output from
`$CARGO_TARGET_DIR/debug/ah` at `2ed9b3809c`; direct reads of
`ah-lib/guides/Recording-Issues.md`, `ah-lib/specs/Milestones-Files.md`,
`specs/Agent-Notification-Channel.md`, `specs/CLI/server.md`, and
`crates/ah-notification-routing/src/agent_session_producers.rs`; and shell
counts over the 53 live files in `issues/`. Every count in
[Measured findings about Agent Harbor's own corpus](#measured-findings-about-agent-harbors-own-corpus)
was re-run for this document rather than carried over.

**Storage is deliberately not a comparison axis.** Agent Harbor's
plain-Markdown `issues/` directory is settled and preferred for this project,
because an issue can be _accidentally discovered in a grep for a symbol or an
error string_. That is not re-argued here. What this document does instead is
label, in the tables, which beads capabilities are a **storage consequence** —
unreachable without an index or a relational store — so a reader can see which
gaps are cheap and which are not.

**This document does not propose an `ah issue` command surface.** That belongs
in a specification, which is being written separately. The verdict column says
only whether a capability is worth wanting.

## The comparison

Columns: what beads has (verbatim from its own help), what Agent Harbor has at
`2ed9b3809c`, the kind of gap, and the verdict. **Gap kind** is one of:

| Label                   | Meaning                                                                                     |
| ----------------------- | ------------------------------------------------------------------------------------------- |
| **missing command**     | reachable over the plain files that already exist; `ah` reading `issues/*.md` and `git log` |
| **missing convention**  | no code needed; a rule or a pointer that is absent or unenforced                            |
| **storage consequence** | not reachable without an index or relational store — the expensive kind of gap              |
| **AH ahead**            | Agent Harbor already has it, or has something strictly better                               |
| **deliberate**          | Agent Harbor does it differently on purpose                                                 |

### Filing

| Capability                   | beads 1.3.0                                                                                                                                                                   | Agent Harbor `2ed9b3809c`                                                                                 | Gap kind                        | Verdict                                                                                   |
| ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ------------------------------- | ----------------------------------------------------------------------------------------- |
| Create an issue              | `bd create [title]` (alias `new`) with over 40 flags: `-t/--type`, `-p/--priority`, `-l/--labels`, `--acceptance`, `--design`, `--notes`, `--external-ref`, `--dry-run`       | the agent writes the Markdown by hand; `ah agent issue confirmed` only _announces_ a file already on disk | **missing command**             | **Yes** — a scaffolding command; hand-writing is the measured source of the heading bug   |
| One-line capture             | `bd q "Fix login bug"` — "Quick capture creates an issue and outputs only the issue ID. Designed for scripting and AI agent integration."                                     | nothing                                                                                                   | missing command                 | Yes — the cheap durable act on discovery                                                  |
| Validate at filing time      | `bd create --validate` — "Validate description contains required sections for issue type"                                                                                     | nothing                                                                                                   | **missing command**             | **Yes** — this is `ah lint` pointed at `issues/`                                          |
| Batch filing                 | `bd create -f <markdown>` ("Create multiple issues from markdown file"), `--graph <json>`                                                                                     | nothing                                                                                                   | missing command                 | No — one file per confirmed defect, by design                                             |
| Choose the owning repository | `bd create --repo <path>` plus `routing.*` with a stated precedence: "1. `--repo <path>` — explicit override, always wins / 2. `routing.mode: auto` … / 3. `routing.default`" | the rule lives in guide prose, and is **broken 5 times in 53** (see below)                                | **missing convention + config** | **Yes, strongly** — the rule is written down, the destination exists, nothing resolves it |
| Machine-checkable spec link  | `bd create --spec-id` ("Link to specification document"); `spec` is a `bd query` field                                                                                        | `## Expected` cites a specification in prose, and the guide _requires_ it to                              | adjacent                        | Partly — the prose citation is richer; only the machine-checkable half is missing         |

### Searching and reading

| Capability           | beads 1.3.0                                                                                                                                                                     | Agent Harbor `2ed9b3809c`                                                            | Gap kind                                                                         | Verdict                                                     |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| Full-text search     | `bd search [query]` — "Search issues across title and ID (excludes closed issues by default)", with "Text queries search titles. Use `--desc-contains` for description search." | `grep -ri` / `rg` over `issues/`                                                     | **AH ahead**                                                                     | n/a — plain grep already beats a title-and-ID search        |
| Structured listing   | `bd list` with over 50 filter flags (`--label-pattern`, `--label-regex`, `--desc-contains`, `--empty-description`, `--overdue`, `--sort`, `-w/--watch`)                         | nothing structured; `grep -l` plus shell                                             | **missing command** for the fields in the file; storage consequence for the rest | Partly — the four header rows are free; see the split below |
| Query language       | `bd query "status=open AND priority>1"` with `AND`/`OR`/`NOT`, grouping, and relative dates ("7d (7 days ago)")                                                                 | nothing                                                                              | mixed                                                                            | Marginal over 53 files                                      |
| Aggregate counts     | `bd count --by-status/--by-priority/--by-type/--by-assignee/--by-label`                                                                                                         | `grep -h … \| sort \| uniq -c`                                                       | missing command                                                                  | Marginal — trivially scriptable                             |
| Show one issue       | `bd show <id>`                                                                                                                                                                  | `cat`; `ah agent issue show <FILE>` exists but is the notification reader            | adjacent                                                                         | Already covered                                             |
| Read a past revision | `bd show --as-of <commit>` — "Show issue as it existed at a specific commit hash or branch (requires Dolt)"                                                                     | `git show <sha>^:issues/<path>`, documented in the guide                             | **AH ahead**                                                                     | n/a                                                         |
| Search closed issues | `--status all`, until `bd gc` decay removes the row                                                                                                                             | `git log -i -S'<term>' -- issues/` pickaxe, and `git grep` over `git rev-list --all` | **AH ahead** — full prose forever, not a summarised row                          | n/a                                                         |
| Raw escape hatch     | `bd sql <query>` ("WARNING: Direct database access bypasses the storage layer.")                                                                                                | `grep`, `rg`, `git log` — the escape hatch _is_ the interface                        | **AH ahead by construction**                                                     | n/a                                                         |

### Dependency graph and work queue

Every row in this group is a **storage consequence**. They are also, on the
measured evidence below, the rows Agent Harbor should _not_ want.

| Capability          | beads 1.3.0                                                                                                                                                          | Agent Harbor `2ed9b3809c`                                                                         | Gap kind                | Verdict                                                                                                                                                                                                                 |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- | ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Typed dependencies  | `bd dep add` with `blocks\|tracks\|related\|parent-child\|discovered-from\|until\|caused-by\|validates\|relates-to\|supersedes`; only `blocks` gates readiness       | `## Related` is free prose; a declared `:depends_on:` edge exists — **on milestones, not issues** | **storage consequence** | Weakly — the edge already exists on the artifact that needs it                                                                                                                                                          |
| Ready-work queue    | `bd ready` — "Show ready work (open issues with no active blockers). … This uses the GetReadyWork API which applies blocker-aware semantics"; `--claim`, `--explain` | nothing                                                                                           | **storage consequence** | **No** — Agent Harbor's work queue is the milestone plan                                                                                                                                                                |
| Blocked view        | `bd blocked`                                                                                                                                                         | nothing                                                                                           | **storage consequence** | No                                                                                                                                                                                                                      |
| Graph visualization | `bd graph --dot/--html` ("Self-contained interactive HTML with D3.js visualization"), `bd dep tree --format mermaid`                                                 | nothing                                                                                           | **storage consequence** | No                                                                                                                                                                                                                      |
| Graph integrity     | `bd graph check` ("Check the dependency graph for cycles, orphans, and other integrity issues"), `bd dep cycles`                                                     | nothing                                                                                           | **storage consequence** | No                                                                                                                                                                                                                      |
| Atomic claiming     | `bd update <id> --claim` — "Atomically claim the issue (sets assignee to you, status to in_progress; idempotent if already claimed by you)"                          | nothing; Agent Harbor assigns work through sessions                                               | **storage consequence** | No — and `issue.confirmed`'s `correlation_id` already does the idempotence job at the notification layer                                                                                                                |
| Transition history  | `bd query` on `started` — "Date/time issue first transitioned to in_progress"                                                                                        | the `Status` cell has a current value and no history                                              | **storage consequence** | No. Note the split: "filed since X" (in the filename), "last touched before X" (`git log -1`) and "closed between X and Y" (`git log --diff-filter=D`) are all free over files — only _within-file transitions_ are not |

### Corpus hygiene

| Capability             | beads 1.3.0                                                                                                                                                                                                                                                  | Agent Harbor `2ed9b3809c`                                                                                                                     | Gap kind               | Verdict                                                                                                                                                                                                                           |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Lint required sections | `bd lint` — "Check issues for missing recommended sections based on issue type", with a per-type table ("bug: Steps to Reproduce, Acceptance Criteria")                                                                                                      | `ah lint` exists and its help reads "Lint AH-specific files (.milestones.org, .status.org, .plan.org)" — `issues/` is not in the dispatch set | **missing command**    | **Yes, strongly** — 9 of 53 files have no `## Evidence`; 18 carry a template bug                                                                                                                                                  |
| Stale detection        | `bd stale --days 30` — "Show issues that haven't been updated recently and may need attention"                                                                                                                                                               | nothing; but the filing date is in the filename and the guide already argues from it                                                          | **missing command**    | **Yes** — cheap, and needs no stored timestamp                                                                                                                                                                                    |
| Implemented-but-open   | `bd orphans` — "Identify orphaned issues - issues that are referenced in commit messages but remain open or in_progress in the database. This helps identify work that has been implemented but not formally closed." (`--fix`)                              | nothing — **yet the guide mandates exactly the input**: closing as fixed requires "Name the file in the fixing commit."                       | **missing command**    | **Yes, strongly** — this is what would have caught the two `fixed` survivors                                                                                                                                                      |
| Exact duplicates       | `bd duplicates` — "Find issues with identical content … Groups issues by content hash" (`--auto-merge`, `--dry-run`)                                                                                                                                         | the guide's search-before-filing step, done by hand                                                                                           | missing command        | Marginal at this corpus size                                                                                                                                                                                                      |
| Near duplicates        | `bd find-duplicates` — "mechanical Token-based text similarity (default, no API key needed) / ai LLM-based semantic comparison (requires ANTHROPIC_API_KEY…)"; "The mechanical approach tokenizes titles and descriptions, then computes Jaccard similarity" | the same manual step                                                                                                                          | **missing command**    | **Yes for the mechanical tier** — and Agent Harbor can run it over _deleted_ issues in git history, which is where a regression lives. Skip the AI tier: it adds a network dependency to a command whose value is working offline |
| Drift umbrella         | `bd doctor --check conventions` — "Check for convention drift (lint warnings, stale issues, orphaned issues). Advisory only - warns, never blocks."                                                                                                          | nothing for `issues/`                                                                                                                         | missing command        | Yes — the umbrella for the three above, and _advisory only_ is the right posture                                                                                                                                                  |
| Status transitions     | `bd reopen`, `bd update -s <status>`, `bd close --reason`, `bd defer`/`bd undefer`                                                                                                                                                                           | edit the `Status` row by hand; **delete the file to close**                                                                                   | **deliberate**         | **No** — see the asymmetry section                                                                                                                                                                                                |
| Extensible statuses    | `status.custom` with behaviour categories: "active — appears in 'bd ready' and default 'bd list' / wip — excluded from 'bd ready' … / done … / frozen …"                                                                                                     | the `Status` cell has **no vocabulary at all**                                                                                                | **missing convention** | **Yes — beads is simply ahead here**, and cheaply. A closed token set in a Markdown cell needs no index                                                                                                                           |
| Decay                  | `bd gc` — "1. DECAY — Delete closed issues older than N days (default 90)"; `bd compact`/`bd flatten` squash Dolt history                                                                                                                                    | closed issues cost nothing and stay fully readable forever via `git show`                                                                     | **AH ahead**           | n/a — beads throws the record away because its history costs disk and merge time                                                                                                                                                  |

### Agent context and integration

| Capability                | beads 1.3.0                                                                                                                                                                                                                           | Agent Harbor `2ed9b3809c`                                                                                                                                                                           | Gap kind                                                                     | Verdict                                                                                                                                               |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| Re-prime after compaction | `bd prime` — "Output essential Beads workflow context in AI-optimized markdown format… Designed for Claude Code, Gemini CLI, and Codex SessionStart hooks to prevent agents from forgetting bd workflow after context compaction."    | the guide is loaded only if something loads it. `ah-lib/roles/fragments/session-capabilities.md` does inject it; the repository's own `AGENTS.md` mentions neither `issues/` nor `Recording-Issues` | **missing convention**                                                       | **Yes** — a pointer in `AGENTS.md` costs one line                                                                                                     |
| Durable project facts     | `bd remember "<insight>"` / `bd recall` / `bd memories` / `bd forget`; `bd kv set\|get`                                                                                                                                               | harness memory                                                                                                                                                                                      | out of scope                                                                 | No                                                                                                                                                    |
| Push on confirmation      | **nothing.** beads has no event channel; its coordination model is polling `bd ready`. The nearest surface is `bd human list` ("List all human-needed beads (issues with 'human' label)") — a label you query, not an event delivered | `ah agent issue confirmed` — a substrate-verified push into the supervisor's notification queue                                                                                                     | **AH-only**                                                                  | see the asymmetry section                                                                                                                             |
| Tracker bridges           | `bd github push/pull`, `bd jira`, `bd linear`, `bd notion`, `bd ado`, `bd export`/`bd import` JSONL                                                                                                                                   | nothing                                                                                                                                                                                             | **storage consequence** (needs a stable per-issue ID to map onto the remote) | No — the guide rules it out: "An issue tracker hosted elsewhere is not a substitute."                                                                 |
| Multi-repo hydration      | `repos.additional` pulls several repositories into one database for "unified cross-repo issue tracking" (`bd repo`); `bd dep add gt-xyz external:beads:mol-run-assignee` resolved at query time                                       | nothing                                                                                                                                                                                             | **storage consequence** — a join needs both sides in one query engine        | No for the join. **But separate the halves**: _routing_ (which repository a file belongs in) is path resolution, not storage, and that half is wanted |

**The shape of the tables is the finding.** Almost everything beads has that
Agent Harbor lacks and should want is a **missing command or convention over
the files it already has**. Only the dependency graph, the ready-queue, atomic
claiming, transition history and the cross-repo join are genuinely
storage-dependent — and those are, on the evidence below, the ones the project
should not want.

## Where beads argues well, in its own words

The owner's instruction for this document was that where beads does something
differently _and_ argues strongly for why, the argument is preserved rather
than only the difference. These are the places where it does.

### Its thesis is explicitly against the artifact Agent Harbor uses

> **Distributed graph issue tracker for AI agents, powered by [Dolt](https://github.com/dolthub/dolt).**
>
> beads provides a persistent, structured memory for coding agents. It replaces
> messy markdown plans with a dependency-aware graph, allowing agents to handle
> long-horizon tasks without losing context.

— `README.md`, `github.com/steveyegge/beads` @ `main`, fetched 2026-10-07

This is a real argument and it lands on a real target: an agent that loses its
context has lost the plan, and a graph it can re-query is a better recovery
surface than a plan it has to re-read. **It is also the argument whose premise
Agent Harbor does not share.** beads' issues _are_ its plan, which is why it
needs `bd ready` to tell an agent what to do next. Agent Harbor's plan is the
milestone file, which already has the declared dependency edge
(`:depends_on:`) and a gating vocabulary; its guide routes planned work _away_
from `issues/` on exactly that basis — "If the work has a home in a milestone,
plan, or roadmap entry, link to that instead of filing. **Issues are for what
has no home yet.**" A ready-queue over `issues/` would be a work queue over the
set of things that are not scheduled work by definition.

### It tells agents to stop keeping Markdown TODO lists

The minimal `AGENTS.md` snippet beads ships ends with a prohibition:

> This project uses bd (beads) for issue tracking.
>
> - Run `bd prime` for workflow context and command guidance.
> - Use `bd ready`, `bd show <id>`, `bd update <id> --claim`, and `bd close <id>`.
> - Use `bd remember "insight"` for durable project facts; keep per-operator
>   preferences in your harness's own memory.
> - Do not use markdown TODO lists for task tracking.

— `README.md`, ibid., fetched 2026-10-07

The last line is aimed at ad-hoc TODO lists at the bottom of whichever file was
open, which is the same failure Agent Harbor's guide opens by naming — "a defect
found while doing other work needs somewhere to go that is not the bottom of
whatever file happened to be open." The two agree about the disease and differ
about the cure. What is worth borrowing is not the prohibition but the fact that
beads puts its convention **where every agent reads it**; Agent Harbor's
`AGENTS.md` does not currently mention `issues/` at all.

### Its argument for Dolt over plain files, in full — and what it leaves out

This is the FAQ entry the owner asked to be found and recorded:

> ### Why Dolt instead of plain SQLite or flat files?
>
> Dolt is a version-controlled SQL database — git semantics at the database
> level:
>
> - **Version-controlled SQL**: full SQL queries with branch, diff, and merge
>   built in
> - **Cell-level merge**: concurrent changes merge automatically at the field
>   level
> - **No separate sync format**: `bd dolt push` / `bd dolt pull` move history
>   natively
> - **Multi-writer**: server mode supports concurrent agents
> - **Portable**: `bd export` produces JSONL for migration and interoperability

— `https://beads.gascity.com/reference/faq.md` § Architecture, fetched 2026-10-07

**Finding: five benefits, and not one word about discoverability.** The FAQ's
answer to the flat-file question never addresses the property Agent Harbor's
choice turns on — that a file in `issues/` can be stumbled upon by a grep for an
error string by someone who was not looking for an issue at all. No page found
in this reading addresses it. So the trade-off this document is asked to keep
visible is one **beads does not acknowledge making**, which is a weakness in the
argument rather than in the implementation. Note also what the same
documentation says about the one artifact that _would_ be greppable:

> Cross-machine sync uses `bd dolt push` / `bd dolt pull` against
> `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is an export for
> viewers and interchange, **not the source of truth or a backup**.

— `README.md`, ibid., fetched 2026-10-07

### Its argument against sequential IDs is strong, and bears on filename identity

> Sequential IDs (`#1`, `#2`) collide the moment two agents or two branches
> create issues concurrently — both mint the same next number, and the merge
> produces two different issues with one ID. Hash IDs like `bd-a1b2` are
> globally unique without coordination

— `https://beads.gascity.com/reference/faq.md` § "Why hash-based IDs instead of sequential?", fetched 2026-10-07

Worth recording because Agent Harbor's identity is a date-and-slug **filename**,
which is coordination-free for the same reason — two agents on two branches
produce two different filenames and the merge keeps both. beads' argument
therefore _supports_ Agent Harbor's choice on the point it is actually about.
The residual cost is the one beads' hash avoids: a filename changes when the
slug is refined and vanishes when the issue closes, which is why the guide ships
a `git show <sha>^:issues/<path>` recipe at all.

### Its status vocabulary solves a problem Agent Harbor has not solved

> Categories control behavior:
> active — appears in 'bd ready' and default 'bd list'
> wip — excluded from 'bd ready', visible in default 'bd list'
> done — excluded from 'bd ready' and default 'bd list'
> frozen — excluded from 'bd ready' and default 'bd list'

— `bd statuses`, `https://beads.gascity.com/cli-reference/statuses.md`, fetched 2026-10-07

beads lets a project add statuses as configuration, each declaring its effect on
the queue. Agent Harbor's `Status` cell has no vocabulary at all (measured
below), so this is a place where beads is **ahead**, cheaply, and — importantly —
**not for storage reasons**. A closed token set with a free trailing annotation
in a Markdown table cell is the same mechanism
`ah-lib/specs/Milestones-Files.md` already specifies for verification entries:
"Leading token must be one of `pending`, `passing`, `failing`. … A trailing
annotation after the verb … is allowed and ignored by the linter."

### Where it concedes its own cost

> bd has 70+ commands - many for AI agents, integrations, and advanced
> workflows. This command shows the ~15 essential commands that human users need
> most often.

— `bd human`, `https://beads.gascity.com/cli-reference/human.md`, fetched 2026-10-07

Of the 108 top-level commands, a minority are about issue tracking as such; the
rest are Dolt plumbing (`dolt`, `migrate`, `bootstrap`, `flatten`, `compact`,
`prune`, `purge`, `gc`, `backup`, `restore`, `sql`), tracker bridges, workflow
machinery (`formula`, `cook`, `mol`, `gate`, `swarm`, `merge-slot`, `promote`)
and setup. That beads ships a command whose job is to hide its own surface is a
fair warning about where a tracker CLI ends up.

## What Agent Harbor has that beads lacks

Checked against beads' full 108-command surface as generated on 2026-10-07; no
equivalent was found for any of these.

| Agent Harbor capability                     | What it is                                                                                                                                                                                                    | Nearest beads surface                                                                                                                                                                 |
| ------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Substrate-verified push**                 | `ah agent issue confirmed` publishes one `issue.confirmed` into the supervisor's queue, admitted only against a durable artifact the substrate can see                                                        | **none.** beads has no event channel; its model is polling `bd ready`                                                                                                                 |
| **The event is a pointer, never the prose** | the defect text quotes the code under examination and is untrusted by construction, so the event carries the artifact's identity and the reading command                                                      | none — `bd show --include-comments` ("Stream full comment bodies in JSON output … may be slow on issues with many comments") streams bodies into agent context with no trust boundary |
| **Coalescing by artifact**                  | `correlation_id` is the file, so repeated confirmation costs the supervisor one line forever                                                                                                                  | none                                                                                                                                                                                  |
| **Deletion as closure**                     | `issues/` holds open issues only; the archive is git history, forever                                                                                                                                         | the inverse — the row persists with `status=closed`, and `bd gc` deletes it after 90 days                                                                                             |
| **Closure reason as an obligation**         | the reason determines a durable artifact _outside_ the issue                                                                                                                                                  | `bd close --reason "..."` writes a string into a row and imposes nothing                                                                                                              |
| **Ground-the-expectation admission rule**   | an expectation must be decided by a specification, or declared unspecified                                                                                                                                    | `bd create --spec-id` records _that_ a spec is referenced; `bd lint` checks sections exist. Neither makes the expectation's grounding a filing condition                              |
| **Milestone verification-entry schema**     | `test_name`, `description`, `status` required; `file` conditional; `vacuity_guard`, `negative_control`, `falsifying_mutation`, `allowed_mocks` optional — with four pointer forms and a check-then-close gate | `bd create --acceptance` is a free-text string; `bd gate` waits on "a human decision, a timer, or a GitHub run or PR" — an external signal, not a named test the tool verifies exists |

Three of these are worth stating at length.

**The admission rule has no analogue.**

> **Confirmation is substrate-verified, not agent-asserted.** An agent saying
> "this is important" is not a reason to interrupt its parent — every agent
> believes its finding matters. The event is admitted only when it names a
> **durable artifact the substrate can check exists**

— `specs/Agent-Notification-Channel.md` § "An issue was confirmed"

A withdrawal is the same check read backwards — admitted exactly when the
substrate can no longer see the artifact. There is nothing like this in beads
because beads has nothing to verify against: its JSONL export is explicitly
"not the source of truth", so no file's existence means anything.

**Closure reason determines a durable artifact, not a status value.** This is
the most unusual piece, and beads has nothing resembling it:

> | Closing as | Before deleting |
> | **fixed** | Nothing. Name the file in the fixing commit. |
> | **invalid** (behaviour was conformant) | If the specification could be misread the way you misread it, clarify the specification. The durable artifact is a clearer spec. |
> | **wont-fix** (a decision not to change it) | Record the limitation or non-goal in the document that owns the behaviour. A decision living only in a deleted issue gets re-filed. |

— `ah-lib/guides/Recording-Issues.md` § "Rules"

So `invalid` and `wont-fix` are not terminal states; they are triggers for a
specification edit. The reasoning — "a decision living only in a deleted issue
gets re-filed" — is a direct consequence of deletion-as-closure: because the
record goes away, the knowledge must move somewhere that does not. beads, whose
rows never go away, never has to confront this, which is why its closure reasons
carry no obligation at all.

**And deletion-as-closure buys a search property beads cannot buy.** The guide's
stated reason is that a resolved issue "describes a reality that no longer
exists; left in place it pollutes every search and misleads the next reader into
thinking the defect is live." Every grep over `issues/` is therefore
automatically a grep over _live_ defects, with no status filter and no stale
rows — which is the mechanical reason the accidental-discovery argument works:
the reader who stumbles on the file does not also have to evaluate whether it is
still true.

**The asymmetry worth keeping in mind.** The artifact Agent Harbor _specified_
— the milestone file, with a format spec, a property schema, a vocabulary and a
linter — is where it is far ahead of beads. The artifact it left as a _guide_ —
the issue file — is where it is behind. That is not a coincidence, and it is the
through-line of the measurements below.

## Measured findings about Agent Harbor's own corpus

Every count here was re-run for this document against `2ed9b3809c` on
2026-10-07, over the **53** live files in `issues/` (confirmed three ways:
`ls -1 issues/ | wc -l`, `find issues -maxdepth 1 -name '*.md'`, and
`git ls-files issues/`). The corpus is byte-identical at `ac184c3052`, two
commits earlier, where the research originally measured it.

> [!NOTE]
> An intermediate pass in this research reported **24** issue files. The real
> number is **53**. Two further counts were corrected during re-verification and
> are flagged in place below.

| Finding                                                                          | Count                             | Why it matters                                                                                                                                                                                                                                           |
| -------------------------------------------------------------------------------- | --------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Files whose `Status` row says **`fixed`**, which the guide forbids               | **2** of 53                       | Closing an issue is deleting its file, so "a resolved issue describes a reality that no longer exists". These two should not exist. `platform/issues/` holds exactly one file, and its `Status` reads `fixed 2026-10-01` — a third instance              |
| Files saying **`Observed in: platform`** while `platform/` has its own `issues/` | **5** of 53                       | The guide is unambiguous: file it "In the repository that owns **the software the defect is in** — not the repository where you noticed it". The destination exists, the rule is written down, and nothing resolves "which repo owns this" for the agent |
| Files with **no `## Evidence` section**                                          | **9** of 53                       | The guide's template lists it unconditionally. Nothing checks                                                                                                                                                                                            |
| Files carrying the template's **`(optional)` inside a heading**                  | **18** of 53                      | All 18 are literally headed `## Suggested direction (optional)` — the template's parenthetical copied into the artifact. A lint would have caught occurrence #1                                                                                          |
| `Status` cell vocabulary                                                         | **none**                          | Measured leading tokens: 49 `open`, 2 `in-progress`, 2 `fixed`. The guide offers only `open / in-progress (with a pointer to the branch or plan)`; in practice the cell is free prose, and the longest value runs **43 words**                           |
| Header-table adherence                                                           | **53/53**                         | All four rows (`Status`, `Recorded`, `Observed in`, `Area`) are present in every file. Seven files add ad-hoc extra rows (`Step`, `Narrowed`, `Key`, `Launch`, `Class`, `Holder of the handle`), so the table is treated as extensible                   |
| Deletion-as-closure, in practice                                                 | **93 filed, 40 deleted, 53 live** | 43% of everything ever filed has been closed by deletion, in the eleven days since the first two files were committed on 2026-09-26. The convention is not aspirational                                                                                  |

**Two counts corrected from the source research.** (1) The source reported the
longest `Status` cell as running to "50 words"; measured, it is **43**. (2) The
source's `Observed in` tally read 45 `agent-harbor` / 5 `platform` / 3
comma-continued; the measured leading-token split is **48 `agent-harbor` and 5
`platform`**. The five-`platform` figure — the load-bearing one — is confirmed;
a further **two** files are observed in `agent-harbor` but name a `platform`
commit parenthetically, so a naive grep for `platform` in the row returns 7 and
should not be read as 7 mis-filings.

### The verification bar is an existence check, confirmed

The admission check for an issue artifact is literally non-emptiness.
Verified at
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

So **any non-empty file under `issues/` is a valid `issue.confirmed` artifact** —
a file containing the single character `x` would pass. The directory itself is
hard-coded a few hundred lines above (`pub const ISSUES_DIR: &str = "issues";`
at `:803`) and resolved as `workspace.repo_root.join(ISSUES_DIR)` with no
configuration consulted.

**What a format specification would change about that.** The notification
channel's strongest claim rests on a property of the _format_, and says so when
contrasting the weaker milestones arm:

> an issue file is a file that exists only because a defect was filed, while an
> executive summary is a field that is always populated.

— `specs/Agent-Notification-Channel.md` § "An issue was confirmed"

That argument is about what an issue file _is_. With the format specified — the
four header rows present and ordered, a `Status` token from a closed set, the
required sections present — the channel could raise its bar from "exists and is
not empty" to a structural check, and the notification spec could cite the
format spec instead of restating a filesystem property. Today it cannot, because
there is no normative source: `ls specs/ | grep -iE 'issue|track|defect'`
returns nothing, while `specs/Agent-Notification-Channel.md` and
`specs/Coordinator-Agent.md` both cite
`ah-lib/guides/Recording-Issues.md` normatively — a document that opens by
saying "This is deliberately project-agnostic" and that "Where a project has its
own policy, that policy wins."

**This is the single most valuable thing a specification would unlock**, and it
is a finding about this repository rather than about beads.

## What this does not establish

- **`bd` was never installed or run.** Every beads claim here is read from its
  README and its generated documentation. The CLI reference is machine-generated
  from `bd help --docs-root`, so flag names and help strings are the binary's own
  text — but behaviour, exit codes and output shapes were not observed. Where
  this document says what a beads command _shows_, it is quoting the help text's
  description, not an observed run.
- **Version alignment is approximate.** The docs site front page reads **1.3.0**;
  npm `@beads/bd` latest is **1.3.1**, published 2026-10-01; both were read on
  2026-10-07. A small number of flags may be one point release stale, and which
  ones is not determinable from the outside.
- **Repository ownership could not be settled.** The README fetched from
  `raw.githubusercontent.com/steveyegge/beads/main/README.md` carries badges and
  install URLs pointing at `gastownhall/beads`. The GitHub REST API was
  unreachable from this environment, so the relationship (organisation rename vs.
  fork) could not be confirmed, and release dates and tags could not be read. The
  two names are treated as one project because the raw content is served under
  both; that was not verified.
- **`bd admin compact` was not fetched.** The README advertises "Compaction:
  Semantic 'memory decay' summarizes old closed tasks to save context window" as
  a headline feature and points at `bd admin compact` for it. That page was not
  retrieved, so its flags are unknown. It is a decay mechanism and therefore in
  the same category as `bd gc`, but it was not read.
- **Whether beads has _considered_ the grep trade-off.** Its FAQ answer to "Why
  Dolt instead of plain SQLite or flat files?" lists five benefits and does not
  mention discoverability, and no page addressing it was found. The honest claim
  is that the trade-off is **unacknowledged in the material read**, not that it
  was never considered.
- **`--json` output schemas.** No page documenting the JSON schema of `--json`
  for most beads commands was found. The one JSON issue body quoted in the
  research came from `core-concepts/issues.md`.
- **Whether `ah lint` could take `issues/*.md` cheaply.** Its discovery is by
  filename suffix, recursive from the repository root, so `.md` is a far broader
  net than `.milestones.org` and would need a directory restriction. How much
  work that is was not established.
- **What `ah search` indexes.** It has `--mode hybrid|keyword` and a `reindex`
  subcommand, so a semantic index exists, but what it covers, whether it reads
  committed files or the working tree, and whether adding an `--issues` scope
  would require a reindex were not established.

## Pointer forward

The design conclusion — an `issue` command surface, the `Status` vocabulary, the
repository-routing configuration, and what belongs in a format specification
versus what must stay a guide — is deliberately **not** in this document. It
belongs in a specification under `ah-lib/specs/`, which is being written
separately; `ah-lib/AGENTS.md` already categorizes that directory as "Formal
machine-parseable format specifications" and lists
`ah-lib/guides/Recording-Issues.md` under guides as methodology, so the
taxonomy has a slot for it.
