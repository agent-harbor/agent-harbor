---
title: Agentic Issue Tracking
status: Draft, Needs-Implementation
last_updated: 2026-12-10
---

<!-- cspell:words beads microdollars RunQuota unfiled Vivafolio -->

# Agentic Issue Tracking

## Summary

How an agent that finds a defect gets it recorded, and what Agent Harbor
provides so that the recording happens the way the workspace's owner wants.

Four parts:

1. **`ah issue`** — a top-level surface for **filing and searching**, as an
   abstraction over issue-tracking backends: in-house files, `beads`, GitHub,
   Linear. Agents are **not required** to use it.
2. **Configuration** that points at the locations of the issue-tracking repos,
   so that an agent not using `ah issue` can still work out how issues should be
   filed here.
3. **`ah agent issue new`** — the in-session filing command, with four
   configuration states, a fork that carries out the investigation, and an
   optional fix-now attempt, which only the user's own configuration can turn
   on and which a total budget per session bounds.
4. **Proxy interception of `TodoWrite`**, which classifies a TODO and rewrites a
   long-term one as a milestone edit or an issue.

Two cross-cutting pieces sit under all four: the **repository policy** that puts
issues and milestones in separate repositories with a `latest` branch pushed to
immediately, and the **daemon's in-memory index** that serves the queries a
linear filesystem scan would otherwise answer, without the files stopping being
the source of truth.

The **artifact** this produces, for the in-house backend, is specified
separately in
[`ah-lib/specs/Issue-Files.md`](../ah-lib/specs/Issue-Files.md) — an **org
file** under `issues/`, with a property drawer, because org is simultaneously
human-readable, GitHub-rendered, editor-supported, greppable **and
machine-checkable**, and the last of those is what lets the substrate depend on
the format instead of hoping agents follow a guide. The **method** — searching
before filing,
grounding an expectation in a specification, deciding whether a finding is a
defect at all — is
[`ah-lib/guides/Recording-Issues.md`](../ah-lib/guides/Recording-Issues.md), or
the house guide that replaces it.

## Placement

This is a **separate document** from the format spec, in top-level `specs/`
rather than `ah-lib/specs/`, for three reasons.

**It specifies behaviour of the `ah` binary, not a file format.**
[`ah-lib/AGENTS.md`](../ah-lib/AGENTS.md) categorizes `ah-lib/specs/` as "Formal
machine-parseable format specifications" and requires of everything in
`ah-lib/`:

> All assets committed to `ah-lib/` must remain completely generic and
> project-agnostic.

— `ah-lib/AGENTS.md` § "Maintenance Guidelines & Rules", rule 1

A command surface, a configuration section with layer precedence, and a fork
policy are none of those things.

**The precedent is exactly this split.** `Feature-Catalog` has its format in
`ah-lib/specs/Feature-Catalog.md` and its command and UI integration in
top-level `specs/Feature-Catalog-WebUI.md`, which opens by pointing at the
other half:

> For the file format specification used by agents, see `ah-lib/specs/Feature-Catalog.md`.

— `specs/Feature-Catalog-WebUI.md:8`

**A process spec folded into one backend's format spec would make that format
the abstraction.** `Issue-Files.md` governs the artifact of **one** backend. This
document is an abstraction over several, of which in-house files is the default.
Nesting the abstraction inside one of its implementations is the wrong
containment, and it would leave a GitHub-backed workspace reading a file whose
title promises a Markdown file layout.

## Implementation Status

Measured at `3ebbf93ae8` against the repository's own build
(`$CARGO_TARGET_DIR/debug/ah`, not the `ah` on `PATH`, which is a stale
system-wide Nix build and answers differently):

| Surface                                          | Status                                                                                                                                                                         |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah agent issue confirmed`                       | **implemented** — `crates/ah-cli/src/agent/issue.rs`                                                                                                                           |
| `ah agent issue withdrawn`                       | **implemented**                                                                                                                                                                |
| `ah agent issue show`                            | **implemented**                                                                                                                                                                |
| `ah agent issue new`                             | **NOT IMPLEMENTED** — `ah agent issue --help` lists `confirmed`, `withdrawn`, `show` and no others                                                                             |
| `ah issue` (top level)                           | **NOT IMPLEMENTED** — `ah issue --help` answers `error: unrecognized subcommand 'issue'`                                                                                       |
| `[issues]` configuration section                 | **NOT IMPLEMENTED** — `specs/Configuration.md` has no such section                                                                                                             |
| `TodoWrite` interception                         | **NOT IMPLEMENTED** — no interception path names the tool                                                                                                                      |
| Issue-file conformance linting                   | **implemented** — `ah lint issues/` runs the rule set of [`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Linting"; 42 files, 0 errors, 3 warnings                        |
| Daemon in-memory issue index                     | **implemented** (2026-11-25) for a hosted checkout's issues and AREQ cards, read over REST — `crates/ah-rest-server/src/workspace_index.rs` (§ "The Daemon's In-Memory Index") |
| Issues as `.org` files                           | **migrated** at `3b69f3f651` — `issues/` holds 42 `.org` and zero `.md`; `platform/issues/` still holds one `.md`                                                              |
| Everything in § "Coverage against the beads CLI" | **NOT IMPLEMENTED** except the rows marked implemented above                                                                                                                   |

Everything in this document other than the rows marked implemented or migrated
above is proposed.
Sections describing proposed surface say so inline, in the `specs/CLI/`
convention (`NOT IMPLEMENTED`).

## `ah issue` — Filing and Searching

Two verbs:

```text
ah issue new     [options]     NOT IMPLEMENTED
ah issue search  <query>       NOT IMPLEMENTED
```

Filing and searching are the whole of the top-level surface. Not closing, not
assigning, not a dependency graph, not a work queue: those are things a backend
may or may not have, and a lowest-common-denominator abstraction over them would
be worth less than reading the backend's own documentation. Filing and searching
are the two operations **every** backend in scope supports and that every agent
needs.

**The command is an abstraction over backends, in the ordinary Agent Harbor
sense.** Agent Harbor defines abstractions that can be implemented in multiple
ways; for issue trackers the implementations in scope are the **in-house files**
backend specified by [`Issue-Files.md`](../ah-lib/specs/Issue-Files.md),
**`beads`**, and traditional trackers — **GitHub**, **Linear**, and others. A
backend is selected per tracker in configuration, never guessed at the point of
use.

**Agents are not required to use it.** This is a deliberate stance, not an
omission. An agent that writes a conformant file into `issues/` with its own
editor has filed an issue, and nothing refuses it; an agent that runs `gh issue
create` against a GitHub-backed tracker has filed an issue. The value of the
command is not that it is the only door. It is that:

- defining it forces the **configuration** below to exist; and
- that configuration is **discoverable**, so any agent — including one that
  never runs `ah` — can read it and work out how issues should be filed in this
  workspace.

The configuration is the deliverable. The command is the forcing function.

### Closure is not a verb here

`ah issue` has no `close`. For the in-house backend, closing an issue is
deleting its file and discharging the obligation the closure reason creates
outside the issue
([`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Closure is deletion"),
which is a `git rm` plus an edit to another document — not a state transition a
tracker command can perform on the agent's behalf. For a backend where closure
_is_ a state transition, the backend's own command does it. An `ah issue close`
that papered over that difference would be the lowest-common-denominator
mistake, in the one place where the two models genuinely disagree.

## Configuration

**NOT IMPLEMENTED.** `specs/Configuration.md` has no `[issues]` section at
`3ebbf93ae8`.

The section follows `specs/Configuration.md` § "Mapping Rules (Flags ↔ Config ↔
ENV/JSON)": TOML sections correspond to subcommand groups, keys preserve dashes,
and

> CLI options that participate in this precedence chain **must not rely on Clap
> `default_value`**. Declare them as `Option<T>` and apply defaults manually
> after configuration has been merged. Otherwise a Clap-supplied default is
> indistinguishable from an explicit CLI override and will incorrectly stomp on
> repo/user/system values.

— `specs/Configuration.md` § "Mapping Rules (Flags ↔ Config ↔ ENV/JSON)"

That rule is load-bearing here and has already been violated in the sibling
surface: `ah milestone create --dir` is declared
`#[arg(long, default_value = "milestones")]`
(`crates/ah-cli/src/milestone.rs:37`), and `ah plan`'s equivalent likewise
(`crates/ah-cli/src/plan.rs:260`), so a repo-scope `milestones.dir` could never
win. **Every flag in this document is `Option<T>` with no Clap default.**

```toml
# <repo>/.agents/config.toml — repo scope
[issues]
default-tracker = "ah"
guide-path = "docs/how-we-file-issues.md"

[[issues.tracker]]
name = "ah"
backend = "files"
repo = "."
dir = "issues"
owns = ["crates/**", "specs/**", "ah-lib/**"]

[[issues.tracker]]
name = "platform"
backend = "files"
repo = "platform-pm"
dir = "issues"
owns = ["platform/**"]

[[issues.tracker]]
name = "upstream"
backend = "github"
project = "owner/name"
```

Fix-now is not in that file. A repository has no say over it (§ "Fix-now is the
user's to enable, and only the user's"):

```toml
# ~/.config/agent-harbor/config.toml — user scope, the only layer that can turn
# fix-now on or raise its bounds
[issues.fix-now]
enabled = true
max-launches = 4
```

`[[issues.tracker]]` is an array of tables, like `[[server]]` and
`[[fleet-followers]]`, because the configuration points at the **locations of
the issue tracking repos** — plural, and § "Repository Policy" is why there is
more than one. A workspace with one repository has one entry; this repository
has two in the checkout (`issues/`, 52 files; `platform/issues/`, 1 file) and a
third outside it (`agent-harbor-pm`, which commit `fc307e787a` moved an issue
to).

### Keys and their layers

The layer column names the **lowest** layer at which setting the key is
meaningful, in the chain of `specs/Configuration.md` § "Configuration Layers and
Precedence". Every key resolves through the ordinary merge, so a higher layer
still wins — **except the `[issues.fix-now]` table**, which is user-scope only:
no layer above or beside the user's own file can set it, and a value from one is
ignored with a report line (§ "Fix-now is the user's to enable, and only the
user's").

| Key                            | Type                  | Lowest meaningful layer | Why there                                                                                                                                                              |
| ------------------------------ | --------------------- | ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `issues.default-tracker`       | `Option<String>`      | **Repo scope** (6)      | Names an entry of `[[issues.tracker]]`, which is repo-shaped. A user-scope value would name a tracker another repo does not have.                                      |
| `issues.guide-path`            | `Option<String>`      | **Repo scope** (6)      | The house guide is a file in the workspace (§ "The follow-house-guide state"). A path is meaningless outside the repo it is in.                                        |
| `issues.tracker[].name`        | `String`, required    | **Repo scope** (6)      | The handle `default-tracker`, `--tracker` and `owns` resolution use.                                                                                                   |
| `issues.tracker[].backend`     | enum, required        | **Repo scope** (6)      | `files` \| `beads` \| `github` \| `linear`. No default: an unnamed backend is **unconfigured**, not "probably files".                                                  |
| `issues.tracker[].repo`        | `Option<String>`      | **Repo scope** (6)      | Workspace-relative path to the repository that owns the tracker. Defaults to `.` after the merge, never in Clap.                                                       |
| `issues.tracker[].dir`         | `Option<String>`      | **Repo scope** (6)      | `files` backend only. Defaults to `issues` after the merge. See the caveat below.                                                                                      |
| `issues.tracker[].project`     | `Option<String>`      | **Repo scope** (6)      | `github`/`linear`/`beads` backends: the remote project handle.                                                                                                         |
| `issues.tracker[].owns`        | `Option<Vec<String>>` | **Repo scope** (6)      | Path globs this tracker owns, resolving § "Which tracker a filing goes to".                                                                                            |
| `issues.fix-now.enabled`       | `Option<bool>`        | **User scope only** (8) | Whether a filing may launch a fix session: spend and concurrency on **this machine, for this person**, not about the repository. Defaults to `false`. See § "Fix-now". |
| `issues.fix-now.agent`         | `Option<AgentChoice>` | **User scope only** (8) | Which agent the fresh fix session runs. Same reasoning, same type as `default-agents`.                                                                                 |
| `issues.fix-now.max-depth`     | `Option<usize>`       | **User scope only** (8) | The loop bound. Defaults to `8` after the merge. See § "The loop bound".                                                                                               |
| `issues.fix-now.max-launches`  | `Option<usize>`       | **User scope only** (8) | The total budget: fix sessions launched below one root session. Defaults to `8`. See § "The fix-now budget".                                                           |
| `issues.fix-now.max-spend-usd` | `Option<f64>`         | **User scope only** (8) | A spend cap over the same sessions. Unset by default. See § "The fix-now budget".                                                                                      |

ENV spellings replace dashes with underscores and keep the `AH_` prefix:
`AH_ISSUES_DEFAULT_TRACKER`, `AH_ISSUES_GUIDE_PATH`. The `[issues.fix-now]` table
has **no** environment spelling and no configuration flag: a value from the
environment, `--config` or the command line is ignored with a report line, as a
repository's is. Flags on `ah agent issue new`: `--tracker`, and `--no-fix-now`,
which declines fix-now for one filing and is not a configuration value
(§ "Fix-now").

**`issues.tracker[].dir` does not move the directory the substrate reads.**
`issue.confirmed` resolves `issues/` from a constant —
`pub const ISSUES_DIR: &str = "issues";`
(`crates/ah-notification-routing/src/agent_session_producers.rs:803`), joined as
`workspace.repo_root.join(ISSUES_DIR)` at `:1197`, with no configuration
consulted. A tracker configured with a different `dir` can be filed into and
searched, and **cannot be confirmed** until that constant becomes
configuration-aware. Say that here rather than letting a reader discover it as a
refusal.

### The measured caveat: a misspelled section is dropped in silence

A configuration layer is all-or-nothing:

> A configuration layer is **all-or-nothing**: a file that does not parse as TOML,
> or that does not validate against the configuration schema, contributes nothing
> rather than contributing the half of itself that was well-formed.

— `specs/Configuration.md` § "A layer that does not load"

But a misspelled **section or key** does not trip that: it is accepted and
ignored. Filed as
`issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.org` — "A
misspelled configuration key or section is silently ignored, so a restraint can
be lost with no diagnostic" — which records the section case as the
security-relevant direction:

> A misspelled section name is indistinguishable from an absent one, so a
> `[sandbox]` table a user wrote to _narrow_ what a session may do —
> `allow-network = false`, a `profile`, a `rw-paths` list — is dropped in
> silence if the section name is mistyped, and the session runs with whatever
> the remaining layers permit.

— `issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.org`
§ "Observed"

The consequence for this document is direct and worth stating where a reader
will configure from it: **`[issue]` instead of `[issues]` produces the
unconfigured state with no diagnostic at all** — and the unconfigured state's
error says "ask the developer", which is the wrong remedy for a typo.
`[issues.fix_now]` instead of `[issues.fix-now]` in the user's file leaves
fix-now off just as silently: the safe direction, but the user who meant to turn
it on is not told. Until that issue is closed, `ah issue config check`
(**NOT IMPLEMENTED**) is the only way to tell a workspace that intended to
configure filing from one that did not: it prints the resolved
`[[issues.tracker]]` set with each value's originating layer, so a dropped
section shows up as an empty set rather than as nothing.

### Which tracker a filing goes to

In order, first match wins:

1. `--tracker <NAME>` on the command.
2. The tracker whose `owns` globs match the path the defect is in. Most specific
   glob wins; a tie is an error naming both trackers, not a coin flip.
3. `issues.default-tracker`.
4. If exactly one tracker is configured, that one.
5. Otherwise: **unconfigured** (§ "The four states").

For a `files` tracker this must agree with
[`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Repository Ownership",
which resolves ownership from the artifact side. The `owns` globs are the
configuration that makes rule 2 decidable in advance, and the measured cost of
not having them is **5 of 52** live files filed in the wrong repository.

## Repository Policy

Issues and milestones are **typically placed in separate repositories**, each
with a `latest` branch to which **all changes are pushed immediately**.
Claiming an issue is a **file edit followed by a push**, and git's ordinary
conflict resolution is what signals a potential conflict.

**This closes R1's plural.** The configuration above points at "the location of
the issue tracking repos" — repos, not repo — because this policy is what makes
there be more than one. A workspace following it has the code in one repository
and the issue and milestone records in others, so `[[issues.tracker]]` is an
array of tables rather than a single `[issues]` key.

**It is a policy, not a transaction.** The distinction is recorded in
[`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "The repository policy",
which tabulates what it gives (detection, an attributable record, no new
machinery, a short window) against what it does not (prevention, atomicity, a
resolution, a bound on the window). The mechanism is the push rejection; nothing
in Agent Harbor arbitrates the race, and nothing needs to, because the agent
that lost learns it from `git push`'s own output.

**What this means for `ah issue` and `ah agent issue new`.** Three concrete
obligations:

- **A filing is not complete at the write.** The command writes the file and
  pushes it to the tracker repository's `latest` branch. A command that returns
  success having only written the working tree has left the record invisible to
  every other agent, which is the state the policy exists to avoid.
- **A push rejection is reported, not retried into a merge.** The caller is told
  the push was rejected and which branch it was rejected from. Resolving it may
  mean the finding is a duplicate of something that landed a second earlier,
  and that is a decision for the agent, not a rebase for the command.
- **The tracker repository may not be the repository the session is working in.**
  `issues.tracker[].repo` names it, and under this policy it usually is a
  different checkout. The session's own branch isolation does not extend to it,
  so a push from inside a CoW branch reaches the real remote — which is correct
  and is worth knowing before an experiment files something publicly.

### What the substrate enforces here, and what it does not

- **Enforced:** the push either lands or is rejected. That is git.
- **Instruction:** pushing immediately rather than at the end of the session,
  and re-reading before re-claiming after a rejection.

## The Daemon's In-Memory Index

**Implemented (2026-11-25) for the REST read surface**
(`crates/ah-rest-server/src/workspace_index.rs`, tested by
`crates/ah-rest-server/tests/workspace_index.rs`), extended to AREQ
cards (§ "Serving it, and what it indexes" below); the `ah issue search`
query surface over it is still **NOT IMPLEMENTED**.

When a project uses Agent Harbor's issue tracking, the **local Agent Harbor
daemon maintains in-memory indices** for the queries that would otherwise
require a full linear scan of the filesystem.

Two properties are the whole point, and they are not in tension:

- **The files remain the source of truth.** The index is derived. Deleting it
  loses nothing, and an agent that bypasses `ah issue` entirely — which R2
  explicitly permits — still sees a complete corpus, because the corpus is the
  files.
- **The files remain grep-discoverable.** This is why the index is not a store.
  A database that became authoritative would take the accidental-discovery
  property away, and that property is the reason for the file layout
  ([`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Closure is deletion").

So the index buys query _speed_ and nothing else. It answers "every issue whose
`:status:` is `in_progress`", "everything filed before a date", "counts by area" —
questions whose honest implementation over files is a scan — without any of them
becoming the only way to ask.

The daemon is the right owner because it already exists per user, already
watches workspaces, and already outlives individual sessions
([`Auto-Daemonization.md`](Auto-Daemonization.md)). An index rebuilt per
invocation would cost more than the scan it replaces.

**This is not the semantic index, and `issues/` is in neither today.** Agent
Harbor already has a persisted SQLite semantic index
([`Semantic-Index.md`](Semantic-Index.md), `crates/ah-semantic-index`), and
measured at `3ebbf93ae8` its scanner walks `specs/`, `.ah/memory/` and whatever
`extra_paths` names — `scan_documents`,
`crates/ah-semantic-index/src/scanner.rs:46` — so `issues/` is not indexed. Its
document types are `Spec`, `DependencyDoc`, `CodeDoc`, `Memory` and `Milestone`
(`crates/ah-semantic-index/src/lib.rs:25`), with no issue type, and
`classify_doc_type` would label a file in `issues/` a `CodeDoc` if one ever
reached it (`crates/ah-semantic-index/src/scanner.rs:153`).

The two indices answer different questions and both are wanted. The semantic
index serves **retrieval** — "what is relevant to this query" — and is
persisted because embedding is expensive. The daemon's index serves
**enumeration and filtering** — "every open issue in this area, filed before
this date" — and is in memory because it is cheap to rebuild from the files and
must never be stale. `extra_paths` is the obvious seam for adding `issues/` to
the semantic index as well; that is a separate, smaller change and this document
does not require it.

### Serving it, and what it indexes

The operator, 2026-11-23: "There is also an existing spec describing how the
daemon builds and maintains an index in memory for issues (and now potentially
areqs)." The index is held by the REST server the daemon embeds
(`crates/ah-rest-server/src/workspace_index.rs`), one per checkout root for the
life of the process, and it serves the workspace index endpoints of
[REST-Service/API.md → Workspaces](REST-Service/API.md#workspaces), which the
WebUI's workspace selector counters and browse page read
([Workspace-Index.md](Workspace-Index.md)).

**What it indexes**, from the checkout of a workspace the server hosts (the
single-user server's `workspace_root` whose `.ah-workspace` identity is the
workspace's; a multi-tenant server hosts none and answers `409`):

- **issues**: every `issues/*.org` file, as its `#+TITLE:` and the four required
  drawer properties of [Issue-Files.md](../ah-lib/specs/Issue-Files.md)
  (`:status:`, `:recorded:`, `:observed_in:`, `:area:`), its status read by
  the vocabulary rule of [Workspace-Index.md → WSIX-AREQ5](Workspace-Index.md#wsix-areq5-the-issue-status-rule-statusproposed);
  `issues/*.md` files are counted as legacy and not listed;
- **AREQ cards**: every `### <NS>-AREQ<n>` card of `specs/**/*.md`, parsed by the
  AREQ ledger's own card parser (`ah_areq_ledger::card`), with its heading's
  line and raw `[status:…]` tag, and the AREQ headings at other levels counted;
- **milestones**: every `milestones/**/*.milestones.org`, parsed by the ledger's
  milestone parser (`ah_areq_ledger::milestones`), for the milestones that cite
  each card, which with the tag decide its status
  ([Workspace-Index.md → WSIX-AREQ6](Workspace-Index.md#wsix-areq6-the-areq-status-rule-statusproposed)).

**How it stays never stale without re-reading the corpus.** Every read first
re-stats the three directories (symlinks are not followed) and re-parses only
the files whose modification time or length changed; a file that disappeared
leaves the index, which is how a closure (a deletion) is seen at once. A read of
an unchanged checkout parses nothing. The revision every response carries is a
digest of the indexed paths and their stamps. Reads of one checkout are
serialized behind its lock, so concurrent readers wait for one refresh. Bounds:
at most 5,000 files of each kind, each read up to 1 MiB; an issue's text is
served up to 256 KiB and an AREQ's spec section up to 400 lines, marked
`truncated` beyond.

What it does not do yet: watch the directories (a read pays the stat walk;
watching is the daemon's workspace watcher's job when it indexes for `ah issue
search`), and index more than the checkout's root repository's `issues/` and
`specs/` (the other trackers of `[[issues.tracker]]` are configuration this
document has not implemented).

### The succession plan

As Metacraft Labs develops **Vivafolio** and **Turing-DB**, two things change:

1. **Turing-DB takes over maintenance of the in-memory indices** from the
   daemon.
2. **Vivafolio files with dynamically populated reports become the primary UX
   surface for humans browsing issues.** Note the scope: the primary surface for
   _humans_. Agents keep reading the files.

Both are specified **externally**, in the `~/m/dev` workspace — Vivafolio under
`~/m/dev/vivafolio-specs/` and Turing-DB under `~/m/dev/reprobuild-specs/`
(e.g. `TuringDB-Core-Extraction.md`). Those documents were **not read for this
specification**; they are named here so the succession is on record and so the
index above is understood as an interim owner rather than a permanent design.

The succession does not change either property. Turing-DB maintaining the index
is still a derived index over authoritative files, and a Vivafolio report
populated from it is a view.

### What this resolves in the beads comparison

`docs/research/Beads-Issue-Tracker-Comparison.md` labels its gaps by kind, and
the expensive label is:

> **storage consequence** — not reachable without an index or relational store — the expensive kind of gap

— `docs/research/Beads-Issue-Tracker-Comparison.md` § "The comparison"

An index held by the daemon is exactly the thing that label says is needed. So
the rows are worth re-reading against it. Resolved, partly resolved, and not
resolved:

| Comparison row                    | Its label                 | Does the index resolve it?                                                                                                                                                                                                                                                                        |
| --------------------------------- | ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Structured listing (`bd list`)    | missing command + storage | **Yes.** The remaining half — fields not in the header table — is a scan the index serves.                                                                                                                                                                                                        |
| Query language (`bd query`)       | mixed                     | **Yes.** `status=open AND priority>1` is an index query. Whether it is worth having over 52 files is a separate question the comparison already raises.                                                                                                                                           |
| Aggregate counts (`bd count`)     | missing command           | **Yes**, and it was already cheap.                                                                                                                                                                                                                                                                |
| Typed dependencies (`bd dep add`) | storage consequence       | **Partly.** The index can serve the _queries_ over edges; it does not decide that issues should carry typed edges, which the comparison judged "weakly".                                                                                                                                          |
| Ready-work queue (`bd ready`)     | storage consequence       | **Mechanically yes, by decision no.** The comparison's verdict stands: Agent Harbor's work queue is the milestone plan, not an issue queue.                                                                                                                                                       |
| Blocked view (`bd blocked`)       | storage consequence       | Same as above.                                                                                                                                                                                                                                                                                    |
| Graph visualization / integrity   | storage consequence       | **Mechanically yes** once edges exist, and this is where Vivafolio's dynamically populated reports land rather than a CLI flag.                                                                                                                                                                   |
| Transition history                | storage consequence       | **No, and it does not need to.** The comparison already splits this: "filed since X", "last touched before X" and "closed between X and Y" are free over git; only _within-file_ transitions are not, and nothing records them. An index over files cannot index what the files never wrote down. |
| Atomic claiming                   | storage consequence       | **No — and R16 answers it instead**, with repository policy rather than storage. See § "Repository Policy".                                                                                                                                                                                       |
| Cross-repo join                   | storage consequence       | **Partly.** One daemon can index several tracker repositories, so a _query_ across them is reachable. The comparison's own split holds: routing is path resolution and is wanted; the join was judged not wanted.                                                                                 |
| Tracker bridges                   | storage consequence       | **No.** The stated blocker is "a stable per-issue ID to map onto the remote", and an in-memory index mints no durable id. The filename is the identity, and it is not stable under a rename.                                                                                                      |

Two of those are worth stating as conclusions rather than rows. **Atomic
claiming leaves the storage-consequence category entirely** — it is answered by
where the files live and when they are pushed, not by what indexes them. And
**transition history stays unavailable**, because it is a gap in what the format
records, not in what can be queried; closing it would mean adding history to the
artifact, which no index can do retroactively.

## Coverage Against the beads CLI

Between the top-level `ah issue` and `ah agent issue`, the two surfaces together
should cover **most of what the beads CLI offers**. The comparison's tables are
the checklist. The split rule is:

- **`ah issue`** — human- and tool-facing, corpus-scoped: filing and searching,
  and the hygiene commands that read the whole corpus.
- **`ah agent issue`** — in-session, session-scoped: the things that only make
  sense because a session is running and has a parent.
- **Out of scope** — with a reason, never silently.

R2 still holds throughout: an agent is **not required** to use `ah issue`.

| beads capability                        | Lands on                          | Why                                                                                                                                                                                                                                                                                                                                        |
| --------------------------------------- | --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `bd create` / `bd new` (scaffold)       | **both**                          | `ah issue new` for a human or a tool; `ah agent issue new` for a session, because only the session version forks and may fix-now.                                                                                                                                                                                                          |
| `bd q` (one-line quick capture)         | **`ah agent issue new`**          | The cheap durable act on discovery is what `--status filed` already is. Quick capture is that command with only `--title`.                                                                                                                                                                                                                 |
| `bd create --validate`                  | **`ah issue lint`**               | Corpus-scoped conformance, per [`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Linting". Also runs at filing time.                                                                                                                                                                                                                   |
| `bd create -f` (batch)                  | **out of scope**                  | One file per confirmed defect, by design. Batch filing files findings nobody investigated.                                                                                                                                                                                                                                                 |
| `bd create --repo` + `routing.*`        | **configuration**                 | `[[issues.tracker]]` and § "Which tracker a filing goes to". The strongest gap the comparison found; it is config, not a flag.                                                                                                                                                                                                             |
| `bd create --spec-id`                   | **`ah issue lint`**               | The machine-checkable half of `## Expected`'s citation: a lint rule that the cited path or heading resolves.                                                                                                                                                                                                                               |
| `bd search`                             | **`ah issue search`**             | R1's second verb. Over files it is grep plus the git-history pickaxe the guide documents; the command bundles both.                                                                                                                                                                                                                        |
| `bd list` (filters)                     | **`ah issue list`**               | Served by the daemon index. The header-table fields are free; the rest is a scan.                                                                                                                                                                                                                                                          |
| `bd query` (query language)             | **`ah issue list`** flags         | A flag set, not a query language. 52 files do not earn a parser; revisit if the corpus crosses an order of magnitude.                                                                                                                                                                                                                      |
| `bd count --by-*`                       | **`ah issue list --count-by`**    | Trivially scriptable today; one flag makes it discoverable.                                                                                                                                                                                                                                                                                |
| `bd show`                               | **already covered**               | `ah agent issue show` exists as the notification reader. `ah issue show` is the corpus-scoped alias.                                                                                                                                                                                                                                       |
| `bd show --as-of`                       | **AH ahead**                      | `git show <sha>^:issues/<path>`. No command needed; the guide documents it.                                                                                                                                                                                                                                                                |
| `--status all` (search closed)          | **AH ahead**                      | The pickaxe over git history returns full prose forever, not a summarised row.                                                                                                                                                                                                                                                             |
| `bd sql` (raw escape hatch)             | **AH ahead by construction**      | `grep`, `rg` and `git log` _are_ the interface.                                                                                                                                                                                                                                                                                            |
| `bd dep add` (typed edges)              | **deferred**                      | The comparison judged it "weakly" wanted, and the edge already exists on milestones. Not specified here.                                                                                                                                                                                                                                   |
| `bd ready` / `bd blocked`               | **out of scope**                  | The work queue is the milestone plan. An issue queue would be a second, rival backlog.                                                                                                                                                                                                                                                     |
| `bd graph` / `bd graph check`           | **out of scope for the CLI**      | Needs edges first, and the human-facing rendering is Vivafolio's job (§ "The succession plan"), not a `--dot` flag.                                                                                                                                                                                                                        |
| `bd update --claim`                     | **repository policy**             | § "Repository Policy": an edit plus a push. No command mints atomicity it does not have.                                                                                                                                                                                                                                                   |
| Transition history                      | **out of scope**                  | The format records no within-file history, and nothing can index what was never written.                                                                                                                                                                                                                                                   |
| `bd lint`                               | **`ah issue lint`**               | The strongest hygiene gap: 8 of 52 files have no Evidence section, 18 carry a template bug. Issues as org files means this runs through `ah lint`'s existing org machinery — the format decision and this gap are one piece of work ([`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Why the data-format property is load-bearing"). |
| `bd stale --days`                       | **`ah issue list --stale`**       | The filing date is in the filename; needs no stored timestamp.                                                                                                                                                                                                                                                                             |
| `bd orphans` (implemented-but-open)     | **`ah issue orphans`**            | The guide already mandates the input — closing as fixed means naming the file in the fixing commit. This is what would have caught the two `fixed` survivors.                                                                                                                                                                              |
| `bd duplicates` (exact)                 | **`ah issue search`**             | A content-hash grouping inside search. Marginal at this corpus size.                                                                                                                                                                                                                                                                       |
| `bd find-duplicates` (near, mechanical) | **`ah issue search --similar`**   | Wanted, and Agent Harbor can run it over _deleted_ issues in git history, which is where a regression lives.                                                                                                                                                                                                                               |
| `bd find-duplicates` (AI tier)          | **out of scope**                  | It adds a network dependency to a command whose value is working offline.                                                                                                                                                                                                                                                                  |
| `bd doctor --check conventions`         | **`ah issue doctor`**             | The advisory umbrella over lint, stale and orphans. Advisory only is the right posture.                                                                                                                                                                                                                                                    |
| `bd reopen` / `bd close --reason`       | **deliberate difference**         | Closure is deleting the file and discharging the reason's obligation outside it. See § "Closure is not a verb here".                                                                                                                                                                                                                       |
| `status.custom` (extensible statuses)   | **the format spec**               | A closed token set in a property drawer needs no index, and `ah lint` already enforces one for milestones. [`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "The `:status:` vocabulary".                                                                                                                                               |
| `bd gc` (decay)                         | **AH ahead**                      | Closed issues cost nothing and stay fully readable forever via `git show`.                                                                                                                                                                                                                                                                 |
| `bd prime` (re-prime after compaction)  | **convention**                    | A pointer in the repository's `AGENTS.md`, costing one line. Not a command.                                                                                                                                                                                                                                                                |
| `bd remember` / `bd kv`                 | **out of scope**                  | Durable project facts are harness memory, not issue tracking.                                                                                                                                                                                                                                                                              |
| `bd github push/pull`, `bd jira`, …     | **`[[issues.tracker]]` backends** | Not a bridge from files to a remote, which needs a stable per-issue id the filename does not provide, but a tracker whose backend _is_ that remote.                                                                                                                                                                                        |
| `bd human list`                         | **AH ahead**                      | `ah agent issue confirmed` delivers an event; beads offers a label you have to query.                                                                                                                                                                                                                                                      |
| `repos.additional` (multi-repo)         | **split**                         | Routing lands on `[[issues.tracker]]`; the cross-repo join is out of scope (§ "What this resolves in the beads comparison").                                                                                                                                                                                                               |

**Where that leaves the coverage target.** Of the capabilities the comparison
found Agent Harbor lacking and judged worth having, every one lands on a named
surface above: filing and scaffolding, validation, routing configuration,
search, listing, counts, lint, stale, orphans, duplicates and the doctor
umbrella. The ones not covered are the five the comparison itself argued against
— the ready queue, the blocked view, graph rendering as a CLI flag, transition
history, and the cross-repo join — plus batch filing, the AI duplicate tier, and
durable project facts, each with its reason in the table. **All of these
surfaces other than `ah agent issue confirmed|withdrawn|show` are
NOT IMPLEMENTED.**

## `ah agent issue new`

**NOT IMPLEMENTED.** The in-session filing command. Its job is to make the
record exist **before** anything else happens, so a finding cannot be lost to a
session that dies, a context that fills, or an agent that gets distracted by the
work it was actually doing.

```text
ah agent issue new --title <TITLE> --area <PATH>... [--tracker <NAME>]
                   [--no-fix-now] [--status filed|provisional|open]
                   NOT IMPLEMENTED
```

It writes the artifact in the `filed` state by default
([`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "The `:status:`
vocabulary"), prints the path, and exits. It does **not** investigate, and it
does **not** publish an `issue.confirmed`: a `filed` record is not confirmable,
and completing the investigation is what makes it so.

`--status provisional` files a finding that was investigated by reading and
that nobody has watched fail, which is what a review or an
[issue-hunting campaign](Fleet-Balance/Issue-Hunting-Campaigns.md#filing-and-confirmation)
produces. The record carries what would demonstrate it, and it is not
confirmable either: an adversarial test that fails for the stated reason is
what moves it to `open`
([`ah-lib/guides/Provisional-Issues.md`](../ah-lib/guides/Provisional-Issues.md)).
Fix-now does not apply to a `provisional` record, because there is nothing
demonstrated to fix yet.

### The four states

R8 names two. A fourth is separated here because conflating it with one of the
others sends the reader to the wrong remedy — the lesson `specs/CLI/executor.md`
already drew for fleet enumeration:

> Three outcomes, and the first two are deliberately different answers because
> they have opposite remedies

— `specs/CLI/executor.md` § "ah executor list"

| State                          | Condition                                                          | Behaviour                                               | Remedy                 |
| ------------------------------ | ------------------------------------------------------------------ | ------------------------------------------------------- | ---------------------- |
| **configured**                 | A tracker resolves and its backend is reachable                    | File, then fork (§ "The filing process")                | —                      |
| **follow-house-guide**         | configured, **and** `issues.guide-path` is set                     | As above, with the house guide replacing Agent Harbor's | —                      |
| **unconfigured**               | No tracker resolves                                                | **Return immediately with an error**                    | **Ask the developer**  |
| **configured but unreachable** | A tracker resolves; its backend cannot be reached or authenticated | Error naming the tracker, the backend and the failure   | **Fix the credential** |

#### The unconfigured state

It returns immediately with an error. No fork, no investigation, no partial
file. The message carries three moves, in this order:

```text
error: the issue filing process for this workspace is not configured.
       Please ask the developer to clarify how issues should be filed.
       Read ah-lib/guides/Configuring-Issue-Filing.md for creating a persistent
       configuration in the workspace once the answers are clear.
```

The three moves are **not configured** / **ask the developer** / **read the
guide**, and all three are required. Dropping the third leaves an agent that was
told to ask a question it cannot act on the answer to; dropping the second
invites an agent to invent a convention. The cited guide is
[`ah-lib/guides/Configuring-Issue-Filing.md`](../ah-lib/guides/Configuring-Issue-Filing.md),
reachable as the file-reference `ah-lib://guides/Configuring-Issue-Filing.md`
(`specs/Configuration.md` § "File references and virtual files") when the
built-in library is not on disk.

#### The follow-house-guide state

`issues.guide-path` is set, so the house guide **replaces** Agent Harbor's guide
in the filing process — not both, and not the house guide appended to ours. Two
documents giving different answers about where a file goes is worse than either
alone.

It is configured as a **direct path to a file**, never as an `ah-lib` overlay.
`--ah-lib-overlay` and the `ah-lib.overlay-path` key replace the built-in
library with a mirrored directory tree
([`Configuration.md`](Configuration.md) § "`[ah-lib]` Section"), which means
creating `<overlay>/guides/Recording-Issues.md` and carrying an overlay
directory forever in order to override one document — too heavy a mechanism for
a single file, and it couples the workspace's filing guide to the layout of
`ah-lib/`, so a future reorganization there silently stops the override
applying.

What the house guide does **not** replace is the artifact format. A `files`
tracker's records still conform to
[`Issue-Files.md`](../ah-lib/specs/Issue-Files.md), because that is what
`ah agent issue confirmed` verifies and what `ah issue lint` reads. A house
guide changes the process, not the format; a different format needs a different
backend.

#### The configured-but-unreachable state

A GitHub tracker with no credential, a Linear tracker that times out, a `beads`
tracker whose binary is absent. The error names the tracker, the backend, and
what failed, and it does **not** suggest asking the developer how issues should
be filed — that question is already answered. It does not fall back to the
`files` backend either: a silent fallback files the finding somewhere nobody
will look, which is the failure mode
[`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Repository Ownership"
exists to prevent.

#### Failing closed must not lose the finding

Both error states fail closed on the **filing**, and that is correct: an issue
written to a guessed location is worse than no issue. But the agent discovered
something real, and in an unattended session nobody may answer "ask the
developer" at all. An error that only exits has lost the finding.

So in both error states, **after** the non-zero exit path has been decided, the
command reports the finding upward by whichever of these is available, in order:

1. **To the parent, through the notification channel.** The finding's text
   cannot ride the channel — it is agent-written prose about material under
   examination, `Trust::External` by construction — so what the parent gets is a
   pointer, on the rule
   `specs/Agent-Notification-Channel.md` § "An issue was confirmed" states as
   "**The event is a pointer, never the prose.**" The pointer is to the unfiled
   finding held in the session's own state, not to a file, because no file
   exists.
2. **Into the session's own final report**, retrievable with
   `ah session report <id>`, which
   `specs/Agent-Notification-Channel.md` § "The final report" makes the single
   advertised command of a finished session. The report must survive its
   workspace, so a finding recorded there outlives an ephemeral branch.
3. **On stderr**, with the finding in full, as the last resort when neither a
   parent nor a session record exists.

The exit status still reflects the failure. Reporting upward is not a fallback
filing and must never be described as one: the issue is **not filed**, and the
report says so in those words.

### The filing process

Once a tracker resolves:

1. **File immediately.** The artifact is written in the `filed` state before
   anything is investigated. This is the point at which the finding stops being
   losable.
2. **Fork the session**, with instructions to (a) follow the issue filing
   process — Agent Harbor's guide, or the house guide if
   `issues.guide-path` is set — and (b) **notify the parent of the result at the
   end**. The fork is the investigation: searching for an existing record,
   grounding the expectation, deciding whether this is a defect at all, and
   either promoting the record to `open` or deleting it and discharging the
   closure obligation. When the observation was read rather than measured, the
   fork promotes the record to `provisional` instead, and writes what would
   demonstrate it.
3. **The fork's end-of-run notification** is the ordinary channel mechanism. A
   fork that promoted the record to `open` runs
   `ah agent issue confirmed --issue <FILE>`, which is admitted against the
   artifact. A fork that left the record `provisional`, or concluded the finding
   was not a defect, reports through its final report, because there is no
   confirmable artifact and `ah agent issue withdrawn` retracts a confirmation
   that was never published.
4. **Optionally attempt a fix** (§ "Fix-now").

The fork is where the work goes rather than the calling session because the
calling session was doing something else. An agent that investigates inline has
abandoned the task it was given, and the context it spends on the investigation
is context the original task does not get back.

### How the fork runs: the resolved working-copy mode

**The branch is on the session's resolved working-copy mode, never on the mode
that was requested.** A session started with a request for `cow-overlay` that
fell back is effectively not CoW, and a filing in it must recognize it as such.

| Resolved mode is          | The fork gets                                                                                                                                                                                                                                                                           |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cow-overlay`             | A **filesystem fork** — a cheap CoW clone — and a **green light to sync the repository state in place at will**: fetch, rebase, check out another commit, run a build. Nothing it does reaches another agent's workspace.                                                               |
| anything else, or unknown | **No filesystem fork.** The fork investigates **without disrupting the work of the other agent in the current workspace**: read-only against the tree, scratch files outside it, no checkout, no index mutation, no branch switch, no build that writes into shared target directories. |

#### Where the resolved mode is read

From the **per-branch record**, which is what the branch commands report.
`specs/CLI/snapshot.md` describes `ah branch list` printing, for each branch
this host recorded a working copy for, its name, path, provider and
working-copy mode —

> the facts that make the printed branch enterable
>
> `--json` carries the same facts as `name`, `exec_path`, `provider` and
> `working_copy`, `null` when nothing was recorded.

— `specs/CLI/snapshot.md` § "ah branch" (the `list` bullet)

`ah branch show` "resolves a branch id **or** a live `--name` against the same
ledger and record, and reports the same facts for that one branch". A session
knows its own branch from `AH_BRANCH_ID`, exported by `ah branch enter`,
`ah branch exec` and `ah branch create --exec`, so the read is
`ah branch show "$AH_BRANCH_ID" --json` and the field is `working_copy`.

The recorded value is the mode the **provider returned** after preparing the
working copy, not the mode requested:
`working_copy: workspace.working_copy.as_str().to_string()` where `workspace` is
the output of `provider.prepare_writable_workspace(...)`
(`crates/ah-cli/src/agent/workspace.rs:1216` and `:1160`), carried into the
record by `record_branch_workspace`
(`crates/ah-cli/src/rest_branch_cmd.rs:2122`). That is the resolution.

**Fail closed on anything that is not exactly `cow-overlay`.** Three values
other than the four modes can appear, and all three mean _not CoW_:

- `null` — this host recorded no working copy for the branch.
- `isolated` — the **request**, not a resolution. `WorkingCopyMode::Isolated` is
  documented as "try CoW overlay, fall back to worktree" and is the default when
  `--working-copy` is absent (`crates/ah-cli/src/rest_branch_cmd.rs:917`), and
  `BranchWorkspace::working_copy`'s own doc comment lists `isolated` among the
  values the record can hold (`crates/ah-local-db/src/branch_workspaces.rs:63`).
  A record reading `isolated` has not told the reader which way the fallback
  went.
- no branch at all — `AH_BRANCH_ID` unset, because the session is not running in
  a branch.

Granting the green light on an unknown mode risks one agent rebasing another
agent's working tree. Withholding it on a genuine CoW session costs the fork
some convenience. The asymmetry decides it.

#### Do not use `ah agent fs status`

`ah agent fs status` reports **provider capability**, not session fact. Its help
reads "Run filesystem detection and report capabilities", and the line in
question is printed from a provider capability flag:

```rust
tracing::info!(target: "ah-cli", "Supports CoW overlay: {}",
    if provider.capabilities.supports_cow_overlay { "yes" } else { "no" }
);
```

— `crates/ah-cli/src/agent/fs.rs:442`

It answers **yes** on a host whose provider can do CoW overlay, including for a
session that requested it and fell back to a worktree. It is the right command
for "could this host do CoW" and the wrong one for "is this session CoW", and
using it here is precisely the request-versus-resolution error this section
exists to prevent.

### What is enforced and what is instructed

The two branches of this process are not the same kind of thing, and a reader
needs to know which is which before relying on either.

**Enforced by the substrate:**

- `issue.confirmed` admission. `verify_confirmation` reads the artifact off
  disk, the publisher accepts nothing but its output, and an assertion with
  nothing there gets a refusal and no event.
- The fork budget. `MAX_FORKS_PER_LAUNCH` is checked by the endpoint, which
  refuses the ninth fork.
- Configuration resolution. An unconfigured workspace gets an error from the
  command, not a note in a prompt.
- Fix-now's switch, its bounds and its budget. The daemon reads them from the
  user's own configuration file, and holds the depth and the budget in its own
  session records, so neither a repository, a task's layers nor the agent's
  environment or flags can turn fix-now on or move a bound (§ "Fix-now is the
  user's to enable, and only the user's", § "The fix-now budget").
- Filesystem isolation. A fork in a CoW branch cannot reach the parent's tree,
  because it is a different tree.

**Carried as instruction to the agent:**

- Filing immediately on discovery rather than at the end of the session.
- The fork following the filing process, and notifying the parent at the end.
- The no-disruption discipline in a shared workspace — nothing prevents a
  session with write access to the tree from checking out another commit.
- Searching before filing, grounding the expectation, and every other judgement
  in the guide.

Agent Harbor relies to some extent on prompt adherence by agents, which is
reasonably good; not everything can be enforced. The split above is recorded so
that a reader can tell which guarantees are mechanical, and so that a future
change that moves an item from the second list to the first is recognizable as a
change.

## Fix-now

**NOT IMPLEMENTED.** A policy that tries to fix the issue immediately after
filing it.

- **A user-scope setting, and a per-filing decline.** `issues.fix-now.enabled`
  in the user's own configuration file turns it on, and nothing else can
  (§ "Fix-now is the user's to enable, and only the user's"). `--no-fix-now` on
  `ah agent issue new` declines it for one filing; a decline spends nothing, so
  any caller may make one. `--fix-now`, the enabling flag of the 2026-11-14
  text, is accepted so that a filing never fails on it, and it enables nothing:
  with fix-now on it changes nothing, and otherwise it is reported as ignored.
- **Soft.** It _tries_. A refusal is a normal outcome, not an error, and the
  issue stays filed. The command's exit status does not depend on whether a fix
  session launched.
- **A fresh session, not a fork.** It is pretty much always smarter to fix in a
  fresh session: a fork inherits the context of whatever the parent was doing,
  which is the wrong context for this work and a large context at that. A fresh
  session starts with the issue and the codebase.

**Which is why the issue description must carry its own grounding.** A fresh
session has no inherited context, so everything it needs must be in the
artifact: the **relevant specifications** and the **relevant implementation
files**, cited. That is not a style preference — it is what makes fix-now
viable at all, and it is the mechanism behind `Issue-Files.md`'s requirement
that `## Expected` cite the document that decides the question and that `Area`
name paths that exist. An issue whose `## Expected` reads "Not specified.
Proposed:" is still fix-now eligible; one with no `## Evidence` is not, because
a fresh session cannot reproduce it.

### Fix-now is the user's to enable, and only the user's

> **Status:** Proposed amendment, 2026-12-10, from a security review finding;
> not yet approved. It changes the 2026-11-14 text in four places: the fix-now
> keys move into an `[issues.fix-now]` table that is user-scope only;
> `--fix-now` no longer enables; the daemon, not the filing command, decides;
> and a total budget per root session joins the depth bound (§ "The fix-now
> budget"). Nothing implements fix-now yet, so the renamed keys break no
> configuration.

**The finding.** As first written, fix-now's switch and its loop bound were
ordinary configuration keys. The table above gave them a _lowest_ meaningful
layer, the user scope, and resolved them through the ordinary merge, in which
the repo-user, DB repo, repo and DB workspace layers, the environment,
`--config` and the command line all outrank the user scope
([Configuration Layers and Precedence](Configuration.md#configuration-layers-and-precedence)).
So a cloned repository's `.agents/config.toml` could carry

```toml
[issues]
fix-now = true
max-fix-depth = 1000
```

and the calling agent could run `AH_ISSUES_FIX_NOW=1 ah agent issue new --fix-now …`.
Either turned on spend-bearing launches the user never enabled, and raised the
only bound on them. That bound was the second half of the finding: it limited
depth and nothing else (§ "The fix-now budget").

**The rule.** Every key of the `[issues.fix-now]` table (`enabled`, `agent`,
`max-depth`, `max-launches`, `max-spend-usd`, and any key added to the table
later, which the rule covers on the day it is added because the rule is the
table's) is **user-scope only**:

| Layer                                                                                                     | Its value of an `[issues.fix-now]` key                                                                                                                                         |
| --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| User scope: `~/.config/agent-harbor/config.toml`, or `$AH_HOME/config.toml`, as the **daemon** locates it | **Read.** The only layer that can turn fix-now on or raise a bound above its default.                                                                                          |
| Managed and system files                                                                                  | **May only narrow**: turn fix-now off, or lower a bound below the user's value. A value that would turn it on or raise a bound is ignored, with a report line.                 |
| Repo-user, DB repo, repo, DB workspace, the workspace file at any revision, DB team, DB org               | **Ignored, with a report line.** These are the layers a repository writes and the ones a task's resolution adds ([Per-task resolution](Configuration.md#per-task-resolution)). |
| The environment, `--config`, the command line                                                             | **Ignored, with a report line.** Inside a session they are the calling agent's input.                                                                                          |

**Why the user scope, and not "trusted scopes".** The floor's existing
`TrustedScopesOnly` shape does not give this, for two measured reasons:

1. It ignores only the **untrusted** tier: repo, repo-user, and a workspace file
   that is not the enrolled revision (`Scope::trust_tier`,
   `crates/config-core/src/provenance.rs`). The environment, `--config`, flags
   and the managed file form the **invoking user's** tier, which
   `apply_trusted_scopes_only_floor` honours
   (`crates/ah-config-types/src/policy_floor.rs`), and the DB repo and DB
   workspace layers count as configured, so they are honoured too.
2. Inside a session the invoking user of `ah agent issue new` **is the agent**.
   It can set any variable and pass any flag, and it can move the user file
   itself: `AH_HOME`, `XDG_CONFIG_HOME` and `AH_USER_CONFIG_LOCATION` are its to
   set for the commands it runs. The launch removes `AH_HOME` from the agent's
   environment (`INTERNAL_ENV_VARS`, `crates/ah-cli/src/agent/start.rs`), which
   stops the agent inheriting it and does not stop the agent setting it. A user
   file found through a session's environment is whichever file the agent
   named.

So the rule is applied where the agent cannot reach it:

- **The daemon decides, not the filing command.** `ah agent issue new` asks for
  an attempt through the session's endpoint, the way it reaches its own fork:
  one endpoint per launch, bound by the process that built the launch, outside
  the sandbox (`crates/ah-cli/src/session_fork.rs`). The request names the filed
  record and nothing else (no enablement, depth, root, budget or agent), and an
  unknown field is refused, as the fork request refuses one
  (`deny_unknown_fields`). The daemon resolves the table from its own
  configuration, reads the depth and the budget from its own session records,
  asks the capacity oracle, and launches or refuses.
- **The mechanism is the security-critical floor's.** Each key of the table is
  a `SecurityCriticalKey` in `ah_config_types::policy_floor` (`enabled` safe at
  `false`; `max-depth`, `max-launches` and `max-spend-usd` stricter when
  smaller; `agent` unordered, so read from the user's file alone), and the table
  is declared in `ah_config_types::key_scopes` as a `host` key with process
  input not admitted
  ([Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)).
  These are the declarations by which Configuration.md floors every other
  security-critical key
  ([monotonic policy floor](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)),
  and by which the command-execution shell, `[sudo]` and the silence-detection
  keys are being put on the floor. Scope admission removes every workspace,
  database, environment, `--config` and flag value at load and reports it. The
  floor then folds the user, managed and system values with the user's file as
  the only layer that may widen: `narrow_layer` with a `may_widen` that admits
  the user layer alone, the shape `data_source_layer_may_widen` gives the
  data-source keys.
- **No reader reads the table's environment spelling on the side.** The `AH_*`
  overlay turns `AH_ISSUES_FIX_NOW_ENABLED` into a flat key,
  `issues-fix-now-enabled` (`crates/config-core/src/env.rs`), which scope
  admission never sees as part of the table. A reader that consulted it in the
  provenance, as `crates/ah-cli/src/layered_setting.rs` consults `AH_PRIORITY`,
  would route around the floor. None may.

**The report line.** Each ignored value is reported once per process, naming the
key and the layer and never the value, as a scope refusal is
([Enforcement at load](Configuration.md#enforcement-at-load)):

```text
warning: issues.fix-now.enabled from the repo layer (.agents/config.toml) is
         ignored: fix-now is set only in the user's own configuration
```

`ah agent issue new` prints the same line for each of its own ignored inputs
(`--fix-now`, and any `AH_ISSUES_FIX_NOW_*` variable in its environment) and
then the daemon's answer, as one line that is never an error and never changes
the exit status:

```text
fix-now: not attempted (not enabled in the user's configuration)
fix-now: not attempted (depth 8 of 8)
fix-now: not attempted (budget: 8 of 8 launches below session <root-id> used)
fix-now: not attempted (no capacity: host room unknown)
fix-now: launched session <id> (depth 2; 3 of 8 launches below session <root-id> used)
```

`ah config --explain-security` and `ah issue config check` show, for every key
of the table, the requested value, the layer that requested it and the
effective value. None of these lines tells the reader how to write the setting
into the user's file: that file is the one layer the agent must not choose.

**Third-party grants.** A session under a third-party BYOS grant gets no fix-now
launches. The daemon refuses its requests, and the `fix-now:` line says so: the
user's switch is about the user's own sessions, not about sessions run under
someone else's grant.

#### Threats

| Threat                                                                                                                     | 2026-11-14 text                                                                             | With this amendment                                                                                                                                                                                          |
| -------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A cloned repository's `.agents/config.toml` or `config.user.toml` turns fix-now on or raises a bound                       | Honoured: repo (6) and repo-user (4) outrank user (8)                                       | Ignored, with a report line                                                                                                                                                                                  |
| A task's layers (the workspace file, the DB repo, workspace, team and org layers, the launch's `--config` and flags) do so | Honoured wherever they outrank the user scope                                               | Ignored, with a report line                                                                                                                                                                                  |
| The calling agent sets `AH_ISSUES_FIX_NOW` (or any `AH_ISSUES_FIX_NOW_*`) or passes `--fix-now`                            | Honoured: the environment (3) and the command line (1) outrank every file                   | Ignored, with a report line; the request carries no enablement                                                                                                                                               |
| The calling agent moves the user file (`AH_HOME`, `XDG_CONFIG_HOME`, `AH_USER_CONFIG_LOCATION`)                            | The filing command would read the agent's file as the user's                                | The daemon locates the user's file from its own environment                                                                                                                                                  |
| A request claims a depth, a root or a budget                                                                               | The depth was a session attribute; no budget existed                                        | Refused as an unknown field; the daemon reads both from its records                                                                                                                                          |
| Each fix session files again, so the fan-out compounds                                                                     | Only depth bounded it: 19,173,960 launches below one session at eight filings each, depth 8 | At most `max-launches` (default 8) below one root session, in total                                                                                                                                          |
| An unsandboxed agent writes the user's file itself                                                                         | —                                                                                           | **Not closed by this section.** Every user-scope key is then the agent's; the Linux sandbox seals the user configuration read-only ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)) |
| An agent launches sessions directly (a nested `ah <agent>`)                                                                | —                                                                                           | **Out of scope.** Not a fix-now launch; the launch path's own bounds apply                                                                                                                                   |

#### Acceptance

M3 and M7 of
[`2026-10-07-agentic-issue-tracking.milestones.org`](../milestones/2026-10-07-agentic-issue-tracking.milestones.org)
test these. Each names the control that must stay green and the mutation that
must turn it red.

1. **A non-user layer cannot turn fix-now on.** With `enabled = true` and
   `max-launches = 64` in a repository's `.agents/config.toml` and
   `config.user.toml`, an enrolled and an un-enrolled workspace file, the DB
   repo and workspace layers, `AH_ISSUES_FIX_NOW_ENABLED`, a `--config` file,
   and as `--fix-now`, no fix session launches, the effective values are the
   defaults, and each value yields one report line naming the key and the
   layer. _Control:_ the same values in the user's file launch one.
   _Mutation:_ removing the table's `key_scopes` entry launches from the
   repository case.
2. **The agent cannot move the user file.** An agent-set `AH_HOME`,
   `XDG_CONFIG_HOME` or `AH_USER_CONFIG_LOCATION` naming a file that enables
   fix-now launches nothing. _Mutation:_ resolving the table in the filing
   command instead of the daemon.
3. **The administrator's files only narrow.** A managed or system value turns
   fix-now off or lowers a bound, and cannot turn it on or raise one.
   _Mutation:_ a `may_widen` that admits every trusted layer.
4. **The budget is the tree's.** The ninth fix-now launch below one root
   session is refused, whether the eight before it were at one depth or spread
   across depths and forks, and two concurrent requests for the last unit
   launch one session. _Mutation:_ counting per session instead of per root.
5. **A spent unit stays spent.** A launch that fails to start, and a session
   killed mid-flight, are not refunded. _Mutation:_ refunding on failure.
6. **The spend cap bounds the running session too.** With `max-spend-usd` set,
   a launch is refused once the tree's reconciled spend reaches it, and a
   running fix session pauses at the remainder. _Mutation:_ checking the cap at
   launch only.
7. **Every refusal is soft.** Each refusal above leaves the issue filed, the
   exit status the filing's, and one `fix-now:` line naming the reason.
8. **The request carries nothing to reset.** A request naming an enablement, a
   depth, a root, a budget or an agent is refused as an unknown field and
   launches nothing.

### The capacity oracle

Fix-now is soft because launching a session is only sometimes possible. The
oracle answers one question: **do we have the capacity to run more sessions on
this computer at this moment?** Not "is the user within their monthly budget",
not "is the fleet healthy" — this computer, right now.

It defines no measure of its own. It reads two verdicts of
[`Fleet-Capacity.md`](Fleet-Capacity.md), the one definition of capacity:

- **This computer's host-room verdict** (Signal 1). It covers CPU headroom and
  pressure, memory, and the free disk that the resources this host holds use up.
  [`Task-Resource-Management.md`](Task-Resource-Management.md) owns what those
  resources are and what may be reclaimed, and a `finished` session still
  counted by the in-use guards is still holding them. The answer is yes on
  `room` or `ok`.
- **The token-surplus verdict** (Signal 2) of the account the fix session would
  use. Its burn rate comes from the LLM proxy's reconciled usage
  ([`LLM-Request-Capture.md`](LLM-Request-Capture.md) § "Preflight token-budget
  gate and exactly-once egress accounting"). The answer is yes unless the account
  is `exhausted` or `unknown`.

**An unreadable signal means no capacity.** If either verdict is `unknown` or
cannot be read, the oracle answers **no**. It
does not answer "probably fine" and it does not fall back to a static
concurrency number. The cost of a wrong **no** is an issue that stays filed —
which is the normal outcome of a soft flag. The cost of a wrong **yes** is a
session launched onto a host that cannot run it, which fails in a way that costs
another session's progress. Those are not symmetric, and fail-closed is the only
defensible direction for a signal whose whole purpose is restraint.

The oracle is not a bound on how many sessions fix-now launches. It answers
whether this computer can run one more now, and a tree of fix sessions that
waits for room is admitted again each time room returns. § "The fix-now budget"
is that bound.

### Degrading to "filed, not fixed"

A fix session launched on a **yes** can still be killed mid-flight: the host
fills up, the oracle's answer stops being true, a reaper claims the branch, the
user quits. The outcome of that must be **"filed, not fixed"** — the issue
exists, in `open` or `in_progress`, and nothing claims a fix happened.

Concretely:

- A fix session that reaches `in_progress` and dies leaves the `:status:`
  qualifier's pointer to the branch or plan in place. That pointer is now stale,
  and the next reader needs to see it as stale rather than as live work, so the
  qualifier names the session id — which `ah session report` resolves even after
  the workspace is gone.
- Nothing publishes an `issue.confirmed` **withdrawal** on a killed fix session.
  A withdrawal is admitted exactly when the substrate can no longer see the
  artifact, and the artifact is still there. The defect is still live; hiding it
  from the one reader that cannot poll is the exact failure
  `specs/Agent-Notification-Channel.md` forbids.
- The issue is never deleted by a failed fix. Deletion is closure, and a killed
  session has not closed anything.

### Failure semantics are not restated here

Agent Harbor tries hard to deal with failed sessions, and the resource
management and session supervision specs are exactly about this. A fix-now
session is an ordinary session and inherits all of it:

- [`Task-Resource-Management.md`](Task-Resource-Management.md) — the three
  crash-tight resource requirements, the reconciler/reaper, the failure-mode
  catalog, and branch lifetime.
- [`Agent-Session-Supervision.md`](Agent-Session-Supervision.md) — **SS-2
  "Remain open until proven terminal"**, which is why a fix session that
  vanishes does not silently become "fixed": a process exit, closed PTY, stale
  heartbeat, non-zero exit code, retry limit, missing credential, daemon
  shutdown or host reboot "is not completion proof by itself". And **SS-3
  "Blocked recovery is non-terminal"**, which is why a fix-now attempt that
  exhausted its retries is still an open obligation: "exhaustion of an automatic
  retry budget does not close the obligation."

Those two requirements already say everything fix-now needs about failure, so
this document states only what is **specific** to issue filing: the
"filed, not fixed" degradation above, and the rule that no failure path deletes
an issue file.

## The Loop Bound

An agent that files an issue, forks to investigate, fixes in a fresh session,
and finds an issue while fixing it has a cycle. Bound it.

The in-session fork endpoint is already bounded, with the reasoning written
down:

> How many forks one launch may take through its endpoint.
>
> Not a round number for its own sake: a fork materialises a snapshot into a
> distinct workspace, so it is the one operation on this endpoint that costs
> real resources, and "forking is cheap" is advice to an agent rather than a
> property of the machine. Eight is enough that no honest use is refused —
> the behaviour the role prompts ask for is one fork per side problem — and
> small enough that an agent stuck in a loop stops at eight workspaces.

— `crates/ah-cli/src/session_fork.rs:140`, documenting
`pub const MAX_FORKS_PER_LAUNCH: usize = 8`

That bound does not cover fix-now, because **a fresh session inherits no
budget**. It is a new launch with a new endpoint and its own counter at zero. So
fix-now needs a bound of its own.

**A depth counter, refused at the same ceiling.** Every session carries an
issue-filing depth, zero for a session fix-now did not launch. The daemon sets a
fix session's depth to its parent's plus one when it launches it, and refuses to
launch a fix-now session from a session at depth 8. The configuration key is
`issues.fix-now.max-depth`, `Option<usize>`, defaulting to `8` after the merge,
and user-scope only like the rest of its table (§ "Fix-now is the user's to
enable, and only the user's").

**The same number, deliberately.** Eight is not re-derived from fix-now's own
economics; it is borrowed so that there is **one number to remember** about how
far an agent's self-directed fan-out can go. A reader who knows the fork ceiling
knows this one. Two ceilings that differ by a little would have to be looked up
every time, and the reasoning quoted above — honest use needs few, a loop needs
bounding — transfers without change.

The depth travels as a session attribute, not as a flag an agent can set, for
the same reason the fork counter lives in the endpoint rather than in the
request: a bound a caller can reset is not a bound.

### The fix-now budget

> **Status:** Proposed amendment, 2026-12-10, with § "Fix-now is the user's to
> enable, and only the user's"; not yet approved.

**Depth bounds the length of a chain, not its width.** A session that files `k`
issues may launch `k` fix sessions, each of which may file `k` more, so the tree
below one session holds up to `k + k² + … + k^D` launches at depth bound `D`.
The fork budget bounds a session's forks, not its filings, so nothing holds `k`
even to eight. At `k = 8` and the default `D = 8` that is `(8⁹ − 8) / 7` =
19,173,960 fix sessions, all launched on the user's account. The capacity oracle does not bound it either
(§ "The capacity oracle"), and neither does the host:
[`Fleet-Capacity.md`](Fleet-Capacity.md#signal-1-host-room) has no session cap.

**So a total budget joins the depth bound.** Every fix-now launch draws from one
budget that belongs to the tree's **root session**: the session at the top, which
a person, a schedule or a manager started. A fork and a fix session inherit the
root of the session they came from, and neither is ever a root; otherwise a fork
would bring a fresh budget, and the fan-out would return through the forks.

| Key                            | Type            | Default | What it bounds                                                        |
| ------------------------------ | --------------- | ------- | --------------------------------------------------------------------- |
| `issues.fix-now.max-launches`  | `Option<usize>` | `8`     | Fix sessions launched below one root session, at every depth combined |
| `issues.fix-now.max-spend-usd` | `Option<f64>`   | unset   | The reconciled spend of those sessions, in US dollars                 |

**Eight launches: the same number again.** It keeps one number to remember
(§ "The loop bound"). Honest use files a few issues in a session and fixes them,
which eight covers; a loop stops at eight sessions instead of at millions. With
both defaults the depth bound is no longer the one that stops a tree, since eight
launches cannot build a chain deeper than eight. It stays for a user who raises
`max-launches`.

**The spend cap is opt-in, and the default says so.** A default dollar cap would
bring the spend ledger's `unpriced_model_policy` with it, whose default refuses
every turn of a model the price table does not know
([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md#layered-precedence-and-monotonic-tightening)),
so it would make fix-now fail outright on such a model rather than bound it. The
launch count is the bound every tree has. A user who also wants a money bound
sets `max-spend-usd`; it is normalised to integer microdollars and counted by the
spend ledger under that specification's accounting rules
(`subscription_accounting` included). When it is set, the daemon refuses a launch
once the tree's reconciled spend reaches it, and launches a fix session with a
per-branch ceiling of what remains, so one session cannot overshoot it. A
session that reaches its ceiling is paused by budget (`SessionStatus::PausedByBudget`),
and the issue stays filed, not fixed.

**Where the budget lives, and why it cannot be reset:**

- The daemon holds the count in the root session's record, and checks and
  increments it **in one transaction, before** the launch. Two filings racing for
  the last unit launch one session.
- A unit is spent at admission, not at success. A launch that fails to start, and
  a session killed mid-flight, are not refunded: a refund would let a launch that
  keeps failing retry without bound.
- The root travels as a session attribute the daemon sets when it launches the
  fix session, as the depth does. No request field, flag or environment variable
  names it.
- The budget is per root session, not per day. A new session a person starts is a
  new root with a fresh budget; a ceiling across sessions is what the ordinary
  `[spend]` caps are for.

**An exhausted budget is the ordinary soft outcome.** Like a **no** from the
capacity oracle, it leaves the issue filed and the command successful
(§ "Degrading to 'filed, not fixed'"), and the `fix-now:` line names the bound.

## Proxy Interception of `TodoWrite`

**NOT IMPLEMENTED.** No interception path in the tree names the tool
(measured: `TodoWrite` appears only in a tool profile fixture,
`crates/llm-api-proxy/src/scenario/tool_profiles.rs:1842`, and in recorder
terminal-state tests).

Skill files already nudge agents to record long-term findings properly, and that
nudge is expected to do most of the work. This path is **additive**: it catches
the case where the agent reaches for its own in-session todo list instead.

### The mechanism

The intercepted tool is **`TodoWrite`**. On a call, the proxy **temporarily forks
the session** to ask the LLM whether the TODO is long-term or specific to the
current session. A long-term verdict is rewritten as **either an edit to a
milestones file or a new issue being filed**.

A temporary fork, rather than a side-channel call, because the classification
needs the session's context to be answerable at all: whether "fix the retry
logic" is session-specific depends on what this session was asked to do. The
fork is discarded once it answers.

The rewrite is a response mutation, so it is an Active Proxy correction and
inherits that spec's invariants — `specs/Active-Proxy.md` § "Core invariants",
in particular **provider-original immutability** (the original item is kept) and
**no authority expansion** (the correction cannot grant the session anything it
did not have). The classifier is a `CorrectionPlugin` in the sense of
§ "Programmable correction interface": it receives the immutable
provider-original item and returns a typed decision, and only the core applies
it.

> The engine MUST NOT invent missing required values, drop unknown keys unless the
> tool contract explicitly defines them as ignorable, reorder positional
> arguments, or choose among union branches using a heuristic.

— `specs/Active-Proxy.md` § "Structured tool-argument correction (follow-on)"

Rewriting `TodoWrite` into a filing is well beyond argument coercion, so it is
**not** one of that section's silent-safe operations. It requires explicit
opt-in: the session must be in an Active Proxy mode and must have selected this
plugin and its rule ids, exactly as § "Programmable correction interface"
requires. It is never on by default.

### Classifying an intercepted TODO

**Four-way, not two-way.** "Long-term or session-specific" is the owner's
framing of the decision, and it is the right first cut, but two of the four
outcomes are hidden inside "long-term" and both matter:

| Verdict              | Rewritten as                                                                                          | Why it is its own class                                                                                               |
| -------------------- | ----------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| **session-specific** | nothing — the `TodoWrite` passes through unchanged                                                    | The common case. An in-session checklist is what the tool is for.                                                     |
| **already recorded** | nothing filed; the TODO is rewritten to **reference the existing record**                             | Filing it again splits the record and usually loses the newer evidence when one of the two is closed.                 |
| **planned work**     | an edit to a **milestone deliverable** ([`Milestones-Files.md`](../ah-lib/specs/Milestones-Files.md)) | Work with a home is not an issue. "Issues are for what has no home yet" is the step that rejects the most candidates. |
| **defect**           | a new issue in the resolved tracker, via the ordinary `ah agent issue new` path                       | A defect has no home, and `issues/` is where it goes.                                                                 |

The issue-versus-milestone distinction is the whole of the sibling format
boundary: an issue records that something is **wrong**, a milestone deliverable
records that something is **planned**. Collapsing them would file every intended
improvement as a defect.

**The fork must search before it files.** `Recording-Issues.md` § "Before filing
— in this order" puts searching for an existing record, open **and** resolved,
second — and checking it is not already planned third. The `already recorded`
and `planned work` verdicts are exactly those two steps, so the classifying fork
runs `ah issue search` (or the backend's own search, or the git-history pickaxe
the guide documents) **before** it returns a `defect` verdict. A classifier that
skips the search cannot distinguish `defect` from `already recorded`, and will
systematically pick the wrong one.

### Precision on the negative class matters more than recall

The classifier should be **biased towards `session-specific`**. A long-term
finding misclassified as session-specific is a missed filing — recoverable, and
the agent's own skill-file nudge is still in play. A session-specific TODO
misclassified as a defect is a file in `issues/` that should not be there, and it
is not recoverable by anything except a human reading it and deleting it.

The reason is mechanical rather than aesthetic. The file layout exists so that
a grep over `issues/` is a grep over live defects
([`Issue-Files.md`](../ah-lib/specs/Issue-Files.md) § "Closure is deletion"), and
that property is what makes accidental discovery work: the reader who stumbles
on a file does not have to evaluate whether it is still true. Over-filing
degrades exactly that — it raises the cost of every future search, for every
agent, permanently, because nothing deletes a wrongly filed issue automatically.
Under-filing costs one finding once.

So the classifier's tuning target is **precision on `defect`**, and the
acceptable error is the false negative.

## Cross-References

- [`ah-lib/specs/Issue-Files.md`](../ah-lib/specs/Issue-Files.md) — the artifact
  format for the `files` backend, and the `issue.confirmed` conformance rules.
- [`ah-lib/guides/Recording-Issues.md`](../ah-lib/guides/Recording-Issues.md) —
  the method the fork follows, unless a house guide replaces it.
- [`ah-lib/guides/Configuring-Issue-Filing.md`](../ah-lib/guides/Configuring-Issue-Filing.md)
  — the guide the unconfigured error cites.
- [`Agent-Notification-Channel.md`](Agent-Notification-Channel.md) —
  `issue.confirmed`, the pointer-not-prose rule, and the final report.
- [`Configuration.md`](Configuration.md) — layer precedence and the mapping
  rules the `[issues]` section follows, and the security-critical floor and key
  scopes the `[issues.fix-now]` table is put on.
- [`Spend-Circuit-Breakers.md`](Spend-Circuit-Breakers.md) — the spend ledger
  the optional fix-now spend cap is counted by.
- [`Task-Resource-Management.md`](Task-Resource-Management.md) and
  [`Agent-Session-Supervision.md`](Agent-Session-Supervision.md) — failure
  semantics for a fix-now session.
- [`Fleet-Capacity.md`](Fleet-Capacity.md) — the host-room and token-surplus
  verdicts the capacity oracle reads.
- [`LLM-Request-Capture.md`](LLM-Request-Capture.md) — the token accounting behind
  the token-surplus verdict.
- [`Active-Proxy.md`](Active-Proxy.md) — the correction framework the
  `TodoWrite` interception is a plugin in.
- [`CLI/snapshot.md`](CLI/snapshot.md) — `ah branch list` / `show` and the
  recorded working-copy mode.
- [`docs/research/Beads-Issue-Tracker-Comparison.md`](../docs/research/Beads-Issue-Tracker-Comparison.md)
  — the 2026-10-07 comparison that produced this design's inputs, and the
  checklist § "Coverage against the beads CLI" is measured against.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — the per-user daemon that
  holds the in-memory index.
- **External, not read for this specification:** Vivafolio under
  `~/m/dev/vivafolio-specs/` and Turing-DB under `~/m/dev/reprobuild-specs/`
  (e.g. `TuringDB-Core-Extraction.md`) — the future owners of the index and of
  the human browsing surface (§ "The succession plan").
