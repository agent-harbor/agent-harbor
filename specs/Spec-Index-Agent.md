---
status: Draft
last_updated: 2026-10-11
---

# The Spec Index Agent — which specs matter for a task

> **Status:** ☐ Proposed; not implemented. Under [`FM-AREQ22`](Manager-Agent.md#fm-areq22-unified-three-part-manager-context-workspace-index-manager-behavior-files-manager-journal),
> the Spec Index artifact is unified into the **Workspace Index (`.ah/workspace-index.md`)** and
> held directly inside the [Manager Agent's cached prefix](Manager-Agent.md#the-managers-three-part-context-live-monitor-deltas-and-zero-compaction-rollover)
> (kept live via `ah agent monitor` diff hunks), eliminating the need for a separate `@spec-index`
> oracle session for Manager decisions while preserving the maintainer and index artifact below.

## Summary

Before working on a task, an agent should read the specifications that govern it.
Finding them is hard in a workspace with hundreds of specs across several
repositories: names are a weak signal, and similarity search returns passages, not
judgement about which documents a change must respect.

The Spec Index agent answers one question — **"which specs should I read for this
task, and why?"** — from a size-bounded **index** of every spec in the workspace
that it has read in full. It is a **materialized**
[persistent agent](Persistent-Agents.md), addressed as `@spec-index`, and the
default backend of [`ah spec ask`](#ah-spec-ask).

It has two parts:

- the **maintainer**, which keeps the index file current as specs change;
- the **oracle**, a synthetic session that has read the index and answers questions
  in short-lived forks.

## The Index

One Markdown file per workspace covering every spec in every enrolled repository:
path, status, a dense summary of what the spec governs, and the terms and
subsystems it owns. It is the workspace artifact `spec-index`, held by the server
with its revisions and materialized into the oracle's working directory
([Persistent Agents](Persistent-Agents.md#bounding-a-materialized-agent-edits-and-rebuilds));
it is not committed to any repository.

The index has a **token budget** (`index-token-budget`, default 30,000). The
maintainer does not truncate to fit; it **weighs** specs — authoritative specs over
retired ones, specs with many inbound links over leaves, current specs over stale —
and chooses how densely to write each entry so that the whole index fits. A
heavily weighted spec gets a paragraph; a peripheral one gets a line.

The layout is deterministic: entries grouped by repository and ordered by path, a
fixed entry template, no timestamps. Two rebuilds from the same specs produce the
same bytes, and therefore the same cacheable prefix.

## The Maintainer

The maintainer runs when specs change, as an ordinary task owned by the
`spec-index` practice. The practice's periodic schedule starts it; each run first
finds the spec commits in enrolled repositories since the commits the current
revision was built from, which the server records with each revision, and ends
without a new revision when there are none. It reads the changed specs and edits the index **in place**
with a line-range edit tool (`replace_lines(start, end, text)`), so each run's
change is a small set of hunks rather than a rewritten file. A run that cannot fit a
change within the budget shortens other entries to make room, still through line-range edits.

Each completed run produces one new **revision** of the index: the run edits a
copy of the current revision materialized into its working directory, and when it
succeeds the server stores the result as the next revision of the `spec-index`
artifact; a failed run stores none.

## The Oracle

The oracle is a synthetic session in which the agent has read the index file in
full, built with the existing session writers and never sent to a model until a
question arrives. Its prompt mode is `fork`: every question is answered by a
short-lived fork, and the oracle itself never takes a turn.

When the maintainer produces a revision, its hunks are appended to the oracle as
**one synthetic edit** — the call the agent's own edit tool would have made — so
the oracle's view stays current while its cached prefix stays valid. Wherever in
the file a hunk lands, it reaches the session as an append.

The oracle is **rebuilt** from the current index, and `@spec-index` re-pointed,
under the materialized-agent rules of
[Persistent Agents](Persistent-Agents.md#bounding-a-materialized-agent-edits-and-rebuilds):
when its cache has expired (the next question would pay a full write anyway), when
the edit log exceeds `max-edit-percent` per cent of the index (default 25), or when
a prefix-breaker changes. It runs in a dedicated directory with no Git state under a
pinned agent, model and tool configuration, because several agents put the working
directory, Git status and date in the cached prefix.

The oracle runs the `spec-index` role, whose prompt (`ah-lib/roles/spec-index/`)
carries the answer contract below and the
[citation discipline](Persistent-Agents.md#what-a-persistent-agent-may-assert).
The oracle's system instructions require an answer of the form:

```text
specs/Persistent-Agents.md — defines the fork contract this task changes
agent-harbor:specs/Configuration.md — the new key must follow its precedence rules
```

one spec per line, most important first, each with the reason it applies, at most
`max-results` lines, and an empty answer when nothing in the index applies.
It must name only paths present in the index. `ah spec ask` passes `max-results`
with the question and parses each line as a path, an em dash and a reason; a line
that does not parse, a path that is not in the index the oracle was built from,
and lines past `max-results` are dropped and reported as oracle errors.

## ah spec ask

```text
ah spec ask [OPTIONS] [QUESTION]

DESCRIPTION: Ask which specs are relevant to a task. Reads the question from the
argument, --question-file, or stdin, and prints one relevant spec per line with
the reason it applies.

OPTIONS:
  --backend <session|semantic-index>   Answering backend (config: spec.ask.backend)
  --session <ALIAS|SESSION_ID>         Session for the session backend
                                       (config: spec.ask.session, default @spec-index)
  --max-results <N>                    Maximum specs returned (config: spec.ask.max-results, default 10)
  --question-file <FILE>               Read the question from a file
  --json                               Emit [{path, reason}] as JSON
```

Backends:

- **`session`** sends the question to a session with
  `ah session prompt <session> --btw` and parses its answer. The session is normally
  `@spec-index`, but any session in `fork` mode, or any session at all, works: the
  question is always forked, never added to the session's history.
- **`semantic-index`** queries the [Semantic Index](Semantic-Index.md) and returns
  its top-ranked specs with the matching passage as the reason. It needs no LLM and
  is the fallback when no `spec-index` practice is enabled.

Without `--backend` or `spec.ask.backend`, the backend is `session` when a
`spec-index` practice is effective for the workspace and `semantic-index` otherwise
([Configuration](Configuration.md#planned-changes-ah-spec-ask)).

Every returned path is checked to exist in the workspace; a path that does not is
dropped and reported on stderr as an oracle error. An empty answer is a valid
result and exits successfully. The command fails, rather than returning an empty
list, when the backend is unavailable: no session at the configured alias, a
suspended or failed oracle, or no Semantic Index.

`ah spec ask` is a general capability any agent may call. The
[Manager](Manager-Agent.md) is instructed to call it when it starts work on a task,
and its answer fills the `{{RELEVANT_CONTEXT}}` slot of the
[New-Task-Triage](Manager-Agent-Invocations.md) prompt, which today is always empty.

## Measuring Whether It Works

Two things are measured continuously, not assumed:

- **Cost**: per question and per rebuild, with cache reads and writes separated, from
  the proxy's [cost and cache accounting](LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting).
  A question that should have been a cache read but was a write is reported.
- **Quality**: an evaluation set built from repository history — commits that changed
  code together with the specs that govern it, paired with the task description of
  the session that made them. Recall of the governing specs, and the rate of
  invented paths, are tracked across index revisions and agent versions.

## Configuration

The `spec-index` practice ([Enabled Practices](Enabled-Practices.md#the-standard-practice-set))
declares the maintainer's schedule and the oracle's `[[persistent_agents]]` part.
Its options:

| Option               | Type                  | Default | Meaning                                                                    |
| -------------------- | --------------------- | ------- | -------------------------------------------------------------------------- |
| `index-token-budget` | positive integer      | 30000   | Size budget of the index file.                                             |
| `max-edit-percent`   | integer from 1 to 100 | 25      | Edit-log size, as a percentage of the index's size, that forces a rebuild. |
| `agent`              | string                | —       | Agent and model the oracle runs on; pinned once chosen.                    |

`max-edit-percent` is an `int` option, because Extension options have no
fractional number type; the range is checked when the part is reconciled
([Extensions → `[[persistent_agents]]`](Extensions.md#persistent_agents)).
"Pinned once chosen" means the oracle records the agent version and model it was
built with, from `agent` or, when it is unset, the workspace default at first
build; a later change of the option or of the installed agent version is a
prefix-breaker and rebuilds the oracle, and nothing else moves it.

`ah spec ask` reads `spec.ask.backend`, `spec.ask.session` and
`spec.ask.max-results` ([Configuration](Configuration.md)); flags override them.

## Acceptance Criteria

- The maintainer keeps the index within budget across spec additions and removals,
  changing it only through line-range edits.
- Two rebuilds from the same specs produce byte-identical index files.
- Each index revision reaches the oracle as exactly one synthetic edit; a question
  after a revision reads the cached prefix and writes only the new edit.
- The oracle is rebuilt on cache expiry, edit-log growth and prefix-breaker changes,
  and `@spec-index` follows the rebuild.
- `ah spec ask` returns existing paths with reasons from either backend, honours
  configuration and flags, and fails visibly when its backend is unavailable.
- The Manager's triage prompt carries the answer.
- Recall on the history-derived evaluation set is reported per index revision.

## Related Specifications

- [Persistent Agents](Persistent-Agents.md) — the type this is an instance of
- [Semantic Index](Semantic-Index.md) — the retrieval backend
- [Spec Writing](Spec-Writing.md) — the existing per-project `Spec-Index.md` format
- [Manager Agent](Manager-Agent.md) and [Manager invocations](Manager-Agent-Invocations.md)
- [Enabled Practices](Enabled-Practices.md)
- [Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)
