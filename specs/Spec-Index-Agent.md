---
status: Draft
last_updated: 2026-11-15
---

# The Spec Index Agent — which specs matter for a task

> **Status:** ◐ Partially implemented. Under [`FM-AREQ22`](Manager-Agent.md#fm-areq22-unified-three-part-manager-context-workspace-index-manager-behavior-files-manager-journal),
> the Spec Index artifact is unified into the **[Workspace Index](#workspace-index)
> (`.ah/workspace-index.md`)**, which Managers read directly in their
> [cached prefix](Manager-Agent.md#the-managers-three-part-context-the-seed-and-the-zero-compaction-rolling-restart),
> so Manager decisions need no separate `@spec-index` oracle session. ✓ Its
> deterministic generator, [`ah spec bootstrap-index`](#ah-spec-bootstrap-index), is
> implemented (`crates/ah-cli/src/spec/bootstrap_index.rs`). ☐ The optional oracle
> (maintainer, oracle and `ah spec ask` below) remains proposed and is not implemented.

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

## Workspace Index

The committed workspace-root Workspace Index combines repository overview and
specification discovery in the single file configured by
`manager_agent.context.workspace-index-path` (default `.ah/workspace-index.md`). It
is distinct from the optional oracle's server-held `spec-index` materialization
described below. Managers consume the Workspace Index directly. An optional oracle
may still use its own materialization; bootstrapping the Workspace Index does not
create or contact an oracle or server.

The bootstrap generator reads the workspace root repository and repositories nested
beneath it. A repository is a directory containing a `.git` directory, a Git
worktree/submodule `.git` file, or a `.git` symlink (the layout of the retired
`repo` tool), which is recognised as a marker without being followed; the
explicitly selected workspace root is included even when it lacks Git metadata.
Repository discovery walks real directories and never follows or traverses a
symlinked directory. It always skips `.git`, `.repo`, `.repro`, `.direnv`, `.yarn`,
`node_modules`, `target` and `vendor`, and never descends into an object store: a
directory with Git's bare repository layout (a `HEAD` entry that is not a
directory, plus `objects/` and `refs/` directories) is not traversed. Other cache
and build-output directories are skipped through each repository's Git ignore
rules, read with Git's `gitignore` semantics and precedence: the `.gitignore` files
from the repository root down to the directory (a deeper file, and a later `!`
pattern, overriding), then `$GIT_DIR/info/exclude` (for a `.git` file, under its
`gitdir:`, and for a linked worktree under its `commondir`; for a `.git` symlink,
through the symlink, as Git reads it, although the marker itself is never followed
for discovery), then the user's global
excludes file (`core.excludesFile`, by default `$XDG_CONFIG_HOME/git/ignore`). The
selected workspace root counts as a repository for this, so its `.gitignore` files
apply even without Git metadata. A symlinked `.gitignore` is not read, as in Git;
a pattern that cannot be compiled is skipped, as Git never rejects an ignore file;
an ignore file that is neither a regular file nor a directory (a FIFO, or `/dev/null`
as `core.excludesFile`) holds no rules and is never read, as in Git; an ignore file
that exists but cannot be read fails the run naming it. An ignored
file is not discovered, and an ignored directory is not entered, so no README,
specification or nested repository beneath it is discovered. Whether a nested
repository is entered follows the enclosing repository's rules; the files inside it
follow only its own. Because the global excludes file belongs to the user, two users
with different global excludes can index the same checkout differently, exactly as
`git status` differs for them.

Each discovered repository owns its root `README*` files (the `README` prefix is
case-sensitive, so `Readme.md` is not one) plus Markdown files recursively under its
`specs/` and `ah-lib/specs/` directories. A Markdown file has the extension `.md`
or `.markdown`, compared ASCII case-insensitively (`.MD` and `.Markdown` count;
`.mdx` does not). A nested repository's files belong only to that nested
repository. Readable Markdown specifications are indexed once by workspace-relative
path; unrelated filesystem content is never indexed. The index output file itself
is never discovered, so an index written under a spec directory (or as a README) is
not indexed by the next run.

Output is deterministic UTF-8 Markdown, grouped by repository and ordered by
workspace-relative path, with no generated timestamp, absolute host path, model
call, or server dependency. Part 1 begins with
`# Part 1 — Workspace & Project Overview`, describes each repository using its
README title and first prose paragraph when available, and links its README
sources. Only a README named exactly `README`, or `README` with the `.md`
extension in any ASCII case (`README.md`, `README.MD`), is read and summarised by
the Markdown rules. Every other root `README*` file (`README.org`,
`README.markdown`, `README.pdf`, …) is linked in Part 1 but never read, so its
content (or a failure to read it, or non-UTF-8 content) neither contributes a
summary nor fails the run; its file name must still be UTF-8 to be linked. Part 2 begins with `# Part 2 — Specification Index`, links every
discovered specification once, and summarizes it from its heading and first prose
paragraph when available. Markdown destinations are escaped for spaces and
punctuation and are relative to the actual index output directory. A repository
without README or specs remains visible in Part 1.

## ah spec bootstrap-index

```text
ah spec bootstrap-index [OPTIONS]

DESCRIPTION: Generate or refresh the workspace's deterministic Workspace Index
and initialize its Manager Journal standing state.

OPTIONS:
  --workspace <path>   Workspace root to scan; default: the effective --repo
                       directory, otherwise the current working directory.
  --output <path>      Index output file; relative paths resolve from workspace
                       root. Default: manager_agent.context.workspace-index-path.
```

The effective configuration uses the CLI's ordinary layered configuration
resolution. The command leaves positional `ah spec <target>` and `ah spec status`
behavior unchanged. An explicit `--output` may point outside the workspace. It
creates missing output parent directories and writes the index through a
same-directory temporary file and atomic rename after discovery and rendering
succeed. An invalid workspace, unreadable owned input, failed directory traversal,
malformed UTF-8 input, or unwritable output fails with a nonzero result naming the
relevant path; a failure never replaces an existing index with partial output.
Symlinks are not followed during discovery. An existing index output symlink is
rejected.

The index's coordinate is its path relative to the workspace root with `/`
separators; for an output outside the workspace it climbs out with `../`
components (for example `../elsewhere/index.md`). Because the Manager Journal reads
`:REFS:` as a comma-separated list, an output (explicit `--output` or the
configured `workspace-index-path`) whose coordinate would contain a comma is
refused with a nonzero result naming the path, before anything is written, whether
or not the standing state already exists. A comma in a directory the workspace and
the output share is not part of the coordinate and is accepted. A coordinate
containing a line break (a newline or carriage return), which would end the
standing state's `:REFS:` property line, is refused the same way.

The standing-state location is
`<manager_agent.context.manager-journal-dir>/standing-state.org`, resolved from the
workspace root. If absent, the command creates it exclusively with a single
`* Standing State` headline, a complete `:PROPERTIES:` drawer containing
`:SCOPE: fleet` and `:REFS: <workspace-relative-index-coordinate>`, and a short
initial body pointing to the generated index; the actual runtime-resolved
manager-journal schema validates it before writing. The command never rewrites an
existing standing-state file, timestamped entry, or manual journal state. If
initial standing-state creation fails, the command reports failure rather than
claiming successful initialization. Existing standing state is retained byte for
byte on refresh. Both outputs are validated and prepared before either is
published, with no transaction guarantee across the two filesystem writes. They are
published in a fixed order: the standing state is created first, then the index is
renamed into place. A failure to create the standing state therefore leaves any
previous index unchanged; a failure of the rename after the standing state was
created fails the run, and a rerun retains that standing state.

## The Index

This section describes the **optional oracle's materialized index**, which is not
the [Workspace Index](#workspace-index) that Managers read and
`ah spec bootstrap-index` generates.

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
