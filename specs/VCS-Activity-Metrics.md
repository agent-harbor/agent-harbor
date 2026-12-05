---
title: VCS Activity Metrics
status: Approved
last_updated: 2026-11-29
---

# VCS Activity Metrics

<!-- cspell:words mergetag gpgsm promtool Pipfile pubspec Podfile openpgp gpgsig subpacket signingkey atext partialclonefilter blobless mailmap gitmailmap numstat noreply sshsig textconv linguist promisor PromQL kts mjs cjs mts cts nims nimble mli exs hrl psm tfvars jsonc mdx adoc asciidoc ipynb lockb pyi hxx ipp cxx dockerfile Containerfile pseudonymize -->

> **Status:** Approved 2026-11-26 by operator, relayed by fm-mgr: the
> operator accepted the recommendation of every open question, Q1 to Q12
> ([§ Open Questions](#open)), and VAM-AREQ1 to VAM-AREQ9 are
> `[status:approved]`. ◐ VAM-M1 (the counting engine, deduplication, file
> types and the local `ah vcs-activity` report), VAM-M2 (OTLP export, the
> series bound, the author label keys, the Grafana dashboard and recording
> rules), VAM-M3 (the author registry from local features), VAM-M4 (the
> forge import) and VAM-M6 (Q2's generated-list additions and the
> `documentation` file type) are implemented; the Prometheus scrape is
> planned. The
> operator's answers of 2026-11-24 to four design questions are recorded in
> [§ Decisions](#decisions) as direction ("decided 2026-11-24 by operator").
>
> **Milestones:** [2026-11-24-VCS-Activity-Metrics](../milestones/2026-11-24-VCS-Activity-Metrics.milestones.org)
> (VAM-M0 to VAM-M6).

## Overview

Agent Harbor already exports metrics to Prometheus and Grafana: OTLP from the
recorder, the LLM proxy and the daemon
([OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
§ "OpenTelemetry Metrics"), and a Prometheus `/metrics` page from the LLM
proxy ([Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md)).
The daemon also keeps a bare mirror of every remote of the user's
repositories, refreshed every few minutes, with a published model of every
branch tip ([Repository-State-Fetcher.md](Repository-State-Fetcher.md)).

This spec adds **VCS activity metrics** derived from those mirrors: for every
author, per repository, the number of commits and the lines added, removed
and edited per file type, over rolling windows of authored dates. The series
are shaped so that a Grafana panel answers "how much did each person change,
where, and in what languages" with one `max` and one `sum`.

The operator's request (2026-11-24): "Extend the current campaign with new
metrics exports derived from the VCS synchronization. Agent Harbor already
exports metrics for easy consumption in Prometheus/Grafana. Offer VCS stats
per author: commits per repo, added/removed/edited lines per file type per
repo. Designed so aggregation is very easy and cheap in Grafana. Aggregating
dozens of metrics is probably cheap enough; most developers won't work on
hundreds of repositories; we adjust after experience."

**Related:** [Repository-State-Fetcher.md](Repository-State-Fetcher.md) (the
data source; this is one of its consumers),
[Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) (the patch-id and
message-digest deduplication reused here),
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
(the OTLP exporter), [Fleet-Observability.md](Fleet-Observability.md) §5 and
§5.1 (metric naming and the planned Prometheus surface, FOBS-M8),
[Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)
(the `host` scope these keys take).

## Implementation Status

| Component                                                       | Status | Milestone |
| --------------------------------------------------------------- | ------ | --------- |
| This spec and its milestone plan                                | ✓      | VAM-M0    |
| Counting engine, deduplication, file types, `ah vcs-activity`   | ✓      | VAM-M1    |
| OTLP export, Grafana dashboard and recording rules              | ✓      | VAM-M2    |
| Author registry from local features (email, signing keys, etc.) | ✓      | VAM-M3    |
| Forge import of author features                                 | ✓      | VAM-M4    |
| Prometheus scrape through the FOBS-M8 surface                   | ☐      | VAM-M5    |
| Generated-list additions, the `documentation` file type (Q2)    | ✓      | VAM-M6    |
| Attributes from the commit's `.gitattributes` only              | ☐      | VAM-M7    |

<a id="decisions"></a>

## Decisions

| ID    | Decision                                                                                                                                                                                                                                                                                                                                                                                                                             | Status                                                  |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------- |
| VAM-1 | **Time model.** Authored-date rolling windows exported as gauges (7d, 30d and 90d, like the badge windows), not observation counters.                                                                                                                                                                                                                                                                                                | decided 2026-11-24 by operator                          |
| VAM-2 | **Branches.** All fetched branches, deduplicated. In the operator's words: "we should control the VCS setup of the agents to ensure patch IDs are used and commits are properly deduplicated. We already defined the deduplication machinery for the badges; it should be reused here."                                                                                                                                              | decided 2026-11-24 by operator                          |
| VAM-3 | **Identity.** "We need a mapping from features to authors — features include email addresses, PGP keys, etc. One author may be recognized by their features. Importing the data from the forge may be done automatically."                                                                                                                                                                                                           | decided 2026-11-24 by operator                          |
| VAM-4 | **Surface.** OTLP from the first export milestone, through the exporter the daemon already runs; a Prometheus scrape through Fleet-Observability's `[observability.metrics]` surface when FOBS-M8 lands (coordinated with it, not duplicated); a node-exporter textfile as a documented alternative. The operator asked whether the daemon already has metrics; the facts are in [§ Where the series are exported](#where-exported). | decided 2026-11-26 by operator, relayed by fm-mgr (Q11) |
| VAM-5 | Everything else in this document: the counting rules, the series and labels, the file-type map, the registry design, the configuration keys and their defaults.                                                                                                                                                                                                                                                                      | approved 2026-11-26 by operator, relayed by fm-mgr      |

<a id="areqs"></a>

## Authoritative Requirements

### VAM-AREQ1: Per-author commit and line statistics per repository and file type `[status:approved]`

From the operator's request of 2026-11-24. For each author and each
repository, Agent Harbor exports the number of commits and the lines added,
removed and edited, the lines split by file type. _Rationale:_ the operator
wants to see who changes what, where, and in which languages, from the
repositories Agent Harbor already mirrors. _Observed by:_ a fixture with two
authors committing Rust and Markdown to two local bare remotes yields the
series of [§ Series](#series) with the values the fixture's own
`git diff -U0` gives (`vam_counts_commits_and_lines_per_author_repo_and_file_type`).

### VAM-AREQ2: Aggregation in Grafana is easy and cheap `[status:approved]`

From the operator's request ("designed so aggregation is very easy and cheap
in Grafana"). Every value is a gauge that is additive over `repo`,
`file_type` and `change`; one change is counted in exactly one series per
window; two machines that mirror the same remotes export identical values, so
`max without (instance, job)` removes the duplicates and `sum by (…)` gives
any total. _Rationale:_ a dashboard must not need joins, rate windows or
per-panel deduplication logic. _Observed by:_ the recording rules of
[§ Grafana recipes](#grafana) pass `promtool test rules` against a fixture
exposition of two machines (`vam_recording_rules_dedupe_two_machines`).

### VAM-AREQ3: Rolling windows of authored dates `[status:approved]`

Restates VAM-1 (decided 2026-11-24 by operator). A commit counts in the
windows `7d`, `30d` and `90d` that contain its author date. The values are
gauges recomputed as time passes. _Rationale:_ "how much did Alice change in
the last 30 days" is a question about when the work was done, and a gauge
answers it at any instant without `increase()` over a counter that restarts
with the daemon. _Observed by:_ advancing the test clock moves a commit out
of `7d` and keeps it in `30d` (`vam_windows_slide_with_the_clock`).

### VAM-AREQ4: Every fetched branch, each change counted once `[status:approved]`

Restates VAM-2 (decided 2026-11-24 by operator). The commits counted are
those of every branch the repository state fetcher mirrors for the user's
remotes. A change that appears as several commits (rebased, cherry-picked,
on a fork and on its upstream) is counted once, by the patch-id and
message-digest rules of
[Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §2, reused by
reference. _Rationale:_ counting only the default branch misses work in
progress; counting every branch without deduplication counts a rebased
branch twice. _Observed by:_ `vam_rebased_and_cherry_picked_changes_count_once`.

### VAM-AREQ5: Authors are recognized by their features `[status:approved]`

Restates VAM-3 (decided 2026-11-24 by operator). An **author** is a person
recognized by any of their **features**: commit email addresses, signing keys
(OpenPGP and SSH), forge accounts. One author has many features; a commit is
attributed to the author its features resolve to. Features can be imported
from the forge automatically. _Rationale:_ one person commits from a work
address, a personal address and a forge no-reply address; counting three
authors makes per-person totals wrong. _Observed by:_
`vam_registry_merges_an_authors_features` (VAM-M3) and
`vam_forge_import_adds_login_and_keys` (VAM-M4).

### VAM-AREQ6: Bounded cardinality, with visible drops `[status:approved]`

The number of exported series is bounded by a configured limit. A series not
exported because of the limit is counted, and the choice of what is dropped
is deterministic, so two machines drop the same series. _Rationale:_ the
operator expects dozens of repositories ("we adjust after experience"); the
bound keeps a machine with hundreds from flooding the user's Prometheus, and
the drop count tells the user to adjust. _Observed by:_
`vam_series_bound_drops_the_least_active_pairs_and_counts_them`.

### VAM-AREQ7: Private by default, never public `[status:approved]`

Repository names and author emails are private data. Nothing of this spec
leaves the machine unless the user enables export in a host-scope
configuration file, and nothing of it ever reaches a public badge, a public
endpoint or the badge ledger. _Rationale:_ the data describes private
repositories and named people; the badge's core invariant
([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) § "Core Invariant")
forbids counting non-Agent-Harbor activity there. _Observed by:_
`vam_exports_nothing_by_default_and_never_feeds_the_badge_ledger`.

### VAM-AREQ8: No load the user notices, and no new network access of its own `[status:approved]`

The counting runs in the daemon (and in a single-tenant server) as a
consumer of the repository state fetcher: it fetches nothing itself, reads
mirrors only through `MirrorReader`, is bounded per pass, and never runs on a
multi-tenant server. The forge import (VAM-M4) is the one component that
calls a network API, and only when the user turned it on. _Rationale:_
RSF-AREQ2 (one shared producer) and RSF-AREQ8 (the fetcher queries no forge
API). _Observed by:_ `vam_runs_no_git_network_command_of_its_own`.

### VAM-AREQ9: Existing surfaces only `[status:approved]`

The series are exported through the daemon's existing OTLP exporter and,
once FOBS-M8 lands, through the Prometheus surface it defines. No second
listener or exporter is added. _Rationale:_ VAM-4; FOBS-AREQ3 already defines
how a user picks surfaces. _Observed by:_ the same value through OTLP and
`ah daemon metrics` (`vam_same_value_through_every_surface`, VAM-M5).

## Non-goals

- Productivity scoring or ranking. The series are counts; what they mean is
  the reader's question.
- Counting anything but commits in the mirrored history: no review comments,
  issues, pull-request state or CI (RSF-AREQ8 keeps the fetcher out of forge
  APIs; the forge import reads identity data only).
- Tags, notes and refs other than branches (the fetcher models branches
  only, [Repository-State-Fetcher.md](Repository-State-Fetcher.md) § "A
  round").
- A hosted (multi-tenant) computation. Its design (tenant credentials,
  per-tenant registries) is a later spec.
- Feeding public telemetry badges. Badges stay Agent-Harbor-attributed.

## Terms

- **Remote**, **mirror**, **checkout**, **consumer**: as in
  [Repository-State-Fetcher.md § Terms](Repository-State-Fetcher.md#terms).
- **Repository** (`repo` label): one remote with a canonical form
  (`host/path`, `canonicalize_remote` in `ah-git-remote-identity`). A
  local-path remote has no canonical form and is not counted in this version.
- **Family**: the remotes that share at least one root commit
  (`git rev-list --max-parents=0` over their branch tips). A fork and its
  upstream are one family; unrelated repositories are not. Deduplication
  runs within a family.
- **Change**: the counting unit. A set of commits of one family that are the
  same work: the same blinded patch id, or (for commits without one) the same
  message digest within the match window ([§ Counting rules](#counting)).
- **Representative**: the one commit of a change whose author, author date,
  remote and line counts the change is counted with.
- **Feature**: an observable property of a commit that identifies a person
  (an email, a signing key, a forge account).
- **Author key**: the stable label value of an author ([§ Author identity](#identity)).
- **Pass**: one recomputation of the counts and the gauges.

<a id="counting"></a>

## Counting rules

`Serves: VAM-AREQ1, VAM-AREQ3, VAM-AREQ4`

### Which commits

1. **Remotes.** Every remote of the fetcher's model that has a canonical
   form and that a checkout of this machine maps to
   (`repository_checkout_remotes`) or that an enrolled workspace contains:
   the remotes the fetcher fetches for the user's own repositories
   ([Repository-State-Fetcher.md § Which repositories](Repository-State-Fetcher.md#which-repositories),
   sources 1 to 3). A remote present only through a consumer interest
   (source 4) is not counted on its own. As implemented (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the
   model does not record which source brought a remote in, so a remote is
   counted when a checkout maps to it or when no live consumer interest
   names it (an enrolled workspace's remote has no checkout mapping and no
   interest); a remote with an interest and no checkout mapping is not
   counted. `include-repos` and `exclude-repos`
   narrow the set ([§ Configuration](#configuration)). The remotes of every
   organization of the daemon are counted once, as one set keyed by
   canonical form: two organizations never share a mirror (RSF), but the
   remote is the same repository and its commits are the same commits.
2. **Branches.** Every branch the model holds for those remotes
   (`refs/rsf/heads/*`, or `<N>/heads/*` in a Reprobuild pool), the
   fetcher's mirror of the remote's `refs/heads/*`.
3. **State, not history of observations.** The counted set at a pass is the
   commits **reachable from the current branch tips** whose author date is
   in the 90-day window. A commit that stops being reachable (an amended
   commit replaced by a force-push, a branch deleted without being merged)
   stops being counted. _Why:_ it makes the value a function of the
   repository's current state, which two machines that mirror the same
   remotes share (VAM-AREQ2); it stops the predecessors of every amended or
   force-pushed commit from being counted as extra work, which patch ids
   cannot catch because an amend changes the patch. The cost (work on a
   branch deleted unmerged disappears from the counts) is accepted
   ([Q6](#q6), decided 2026-11-26: reachable state, revisited after use).
4. **Walk.** `git rev-list --since=<now − 90 d − 1 d>` over the tips, then
   filtered by author date. `--since` limits by committer date
   (<https://git-scm.com/docs/git-rev-list>, "Commit Limiting"); a commit's
   committer date is its author date or later in every normal workflow
   (rebase and cherry-pick keep the author date and set a new committer
   date), so the walk reaches every commit authored in the window. A commit
   whose committer date precedes its author date by more than the one-day
   slack (a skewed clock) can be missed; that is accepted.
5. **Merges** (more than one parent) are not counted in commits or lines:
   their lines are the conflict resolution, and the commits they merge are
   counted themselves. They are counted, per author, in their own gauge
   `ah_vcs_author_merges`.
6. **Empty commits** (no diff) are counted as commits with no lines.
7. **Author date** is the commit's author date (`%at`). A date more than one
   day after the pass's `now` is not counted and is reported as
   `reason="future_date"` ([§ Series](#series)). A date at most one day
   after `now` counts as `now` (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the windows end at `now`, and the
   day of slack is for the committing machine's clock.

### Deduplication (reusing the badges machinery)

The rules are those of [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md),
reused by reference and not restated:

- **Patch id**: `patch_id_sha256` of §1 item 4 (`SessionGitCommitPatchId`):
  `hex(SHA256("ah-badge-patch-v1:" || patch_id))` over what
  `git patch-id --stable` prints for the commit's `git diff-tree -p -M --root`
  patch. In a mirror it is read with `MirrorReader::patch_ids` and the exact
  `git log` options the periodic merge detector uses
  ([Repository-State-Fetcher.md § Badge merge detection](Repository-State-Fetcher.md#badge-merge-detection-public-telemetry-badges-m6-the-periodic-detector),
  item 5), so the user's diff settings cannot change it. Code:
  `ah_badge_attribution::patch_id_digest`.
- **Message digest**: `message_digest_sha256` of §1 item 4
  (`SessionGitCommitMessageDigest`), the canonical message rule included.
  Code: `ah_badge_attribution::commit_message_digest`.
- **Patch-id merge**: commits of one family with the same patch id are one
  change (§2, "Commit ledger rules": "a row with the same `patch_id_sha256`
  in the same repository is the same change under a new id").
- **Commits without a patch id** (§2, "Commits without a patch id", operator
  decision 2026-11-12): matched by message digest within
  `BADGE_MESSAGE_MATCH_WINDOW_SECS` (14 days), ranked as that rule ranks,
  with chains absorbed; a commit with a patch id is never absorbed; one with
  no digest is counted on its own. Code:
  `ah_domain_types::telemetry_badge::fold_message_duplicates`.

Two parameters differ from the badge ledger, and only these:

| Parameter                      | Badge ledger                                                      | VCS activity metrics                                                                                                                                                |
| ------------------------------ | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Scope of a match               | one user's rows of one `repo_fingerprint`                         | one family (a fork and its upstream match each other)                                                                                                               |
| Timestamp compared and counted | `first_observed_at` (an agent cannot set it; the badge is public) | the author date (VAM-1). The rationale the badge gives for not trusting author dates is an adversarial public counter; here the reader is the repository's own user |

`fold_message_duplicates` therefore moves from taking `BadgeLedgerCommit`
rows to taking any row that exposes a patch id, a message digest, a
timestamp and a commit id (a trait in `ah-domain-types`); the badge rollup
calls it with `first_observed_at`, this consumer with the author date. The
badge ledger's behaviour is unchanged, which its existing tests
(`crates/ah-analytics/tests/user_badge_rollup.rs`,
`crates/ah-local-db/tests/telemetry_badges.rs`) keep checking.

**The representative** of a change is its commit with the earliest author
date, then the smallest commit id. Its author, author date and line counts
are the change's. Its remote (the `repo` label) is, among the family's
remotes whose branches reach it: a remote whose default branch reaches it,
else any; ties by the smallest canonical form. As implemented (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr):
"reach it" is "reach any commit of the change" (a rebased copy merged
upstream makes the upstream's default branch reach the change, though the
representative may be the fork's original); a merge commit's remote is
chosen by the same rule for the merge alone. The patch-id merge runs
first; the message fold then takes each patch-id group as one row (its
earliest member) beside the commits without a patch id. So a change merged upstream
from a fork is counted under the upstream, and a change only on a fork under
the fork.

**"We should control the VCS setup of the agents"** (VAM-2). Patch ids
deduplicate only when the same diff is replayed. Agent sessions should
therefore not rewrite commits in ways that change their patch (squashing
after review is the main case) unless the workflow wants the squash counted
as the change. Commit-message conventions also matter, because the message
digest is the fallback. What Agent Harbor configures in an agent's Git setup
for this is a follow-up for the owner of the agents' Git configuration
([Q9](#q9), decided 2026-11-26); this spec does not change any agent
setup.

### Lines

Per non-merge commit, from one read in the mirror:

```text
git log --no-walk=unsorted -p -r -M --root --unified=0 --inter-hunk-context=0
        --diff-algorithm=myers --no-ext-diff --no-textconv --no-color
        --ignore-submodules=all --src-prefix=a/ --dst-prefix=b/ --no-relative
        --format=<commit header> <commit ids…>
```

(the badge detector's option set with zero context; `--no-show-signature`
is added, so a user's `log.showSignature` cannot make the read run a
signature program, (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr)). The patch ids are read in a
separate `git log -p` with the detector's own options, shared in code as
`ah_badge_attribution::MIRROR_PATCH_LOG_OPTIONS` so the two consumers
cannot drift (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr). Per file, each hunk
header `@@ -a,s +c,t @@` (an omitted count is 1; GNU diff's unified format,
<https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html>,
which Git's patch output follows, <https://git-scm.com/docs/diff-generate-patch>)
gives:

- `edited = min(s, t)`, the lines replaced in place;
- `added = t − edited`, `removed = s − edited`, the remainder.

So `added + edited` and `removed + edited` equal what `git diff --numstat`
reports for the file with the same algorithm, and a dashboard that wants
numstat's figures sums `change=~"added|edited"`. Zero context
(`--unified=0`, <https://git-scm.com/docs/git-diff#Documentation/git-diff.txt--Ultngtt>)
makes every hunk one contiguous changed region, so a hunk that removes 3
lines and adds 5 is 3 lines edited and 2 added. The algorithm is named,
not read from `diff.algorithm`, because numstat totals depend on it and two
machines must agree. This definition of `edited` is decided ([Q1](#q1),
option A, 2026-11-26).

- **Binary files** (Git prints `Binary files … differ`, no hunk): no lines.
- **Renames** (`-M`, Git's default 50 % similarity): the lines are the
  content diff between the old and the new path; the file type is the new
  path's. A pure rename counts no lines. Copies are not detected (no `-C`),
  so a copied file's lines count as added.
- **Submodules** (`--ignore-submodules=all`): a gitlink change counts no
  lines.
- **Whitespace-only changes** are lines like any other.
- **A diff over the reader's 64 MiB bound** (`MirrorReader::patch_ids`'
  bound, RSF): the commit is counted, its lines are not, and it is reported
  as `reason="diff_too_large"`. As implemented (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the line read
  goes through `MirrorReader::diff`, the bounded read `patch_ids` itself
  uses, which fails with the new `GitFailureKind::OutputTooLarge` (so a
  commit too large to read is told from one that could not be read); a
  failing batch is halved until the failing commit is alone, and that
  commit's metadata is read without its patch.

### Generated, vendored and lock files

Decided ([Q2](#q2), option A, 2026-11-26): such files are **classified, not dropped**.
They take one of three reserved file types before the extension map is
consulted, so their lines are visible and any dashboard can exclude them with
`file_type!~"generated|vendored|lockfile"`:

1. `vendored`: a path with a component `vendor`, `third_party`,
   `third-party`, `node_modules` or `.yarn` (the badges' vendored list,
   [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §1,
   `SessionRepoInventorySample`), or a path whose `linguist-vendored`
   attribute is set.
2. `generated`: a path whose `linguist-generated` attribute is set
   (<https://github.com/github-linguist/linguist/blob/main/docs/overrides.md>),
   or a name ending `.min.js`, `.min.css`, `.pb.go`, `_pb2.py`, `.g.dart`,
   `.snap` or `.designer.cs` (the last two added in VAM-M6, decided with
   [Q2](#q2) 2026-11-29; names are compared lowercased, so
   `Form1.Designer.cs` is generated). `.snap` is any file so named, not only
   one under a `__snapshots__` directory, as the decision names `*.snap`.
3. `lockfile`: `Cargo.lock`, `package-lock.json`, `yarn.lock`,
   `pnpm-lock.yaml`, `bun.lockb`, `flake.lock`, `poetry.lock`, `uv.lock`,
   `Pipfile.lock`, `Gemfile.lock`, `composer.lock`, `go.sum`, `mix.lock`,
   `pubspec.lock`, `Podfile.lock`.

After the three, VAM-M6 adds a fourth class, decided with [Q2](#q2)
2026-11-29: `documentation`, a path whose `linguist-documentation`
attribute is set. Its place (amended in VAM-M6, _Approved 2026-12-01 by ZK (the VAM-M6 amendments)._) is after `vendored`, `generated` and `lockfile`, before the exact names and the
extensions. A path that is also vendored, generated or a lock file keeps
that class, so `file_type!~"generated|vendored|lockfile"` excludes exactly
what it excluded before VAM-M6, and documentation, which is hand-written,
stays in the hand-written views; a documentation path takes
`documentation` whatever its name or extension (`docs/Makefile` too).
Linguist applies the three attributes independently: each only removes a
file from the language statistics
(<https://github.com/github-linguist/linguist/blob/main/docs/overrides.md>),
so it orders nothing, and the order is this label's. Only the attribute
marks a path (amended in VAM-M6, _Approved 2026-12-01 by ZK (the VAM-M6 amendments)._): the
map has no built-in
documentation paths (Linguist has defaults, such as `docs/` and `README`,
which `-linguist-documentation` exists to undo; the decision names only
the paths `.gitattributes` marks), so an unset, `false` or unspecified
`linguist-documentation` marks nothing and has nothing to undo.

Attributes are read from the commit's own tree with
`git check-attr --source=<commit> linguist-generated linguist-vendored linguist-documentation -- <paths>`
(<https://git-scm.com/docs/git-check-attr>, Git 2.40 or later), so they are
the repository's at that commit. `check-attr` is a read-only command that
`MirrorReader` does not list today; VAM-M1 adds it. `check-attr` runs
with `-c core.attributesFile=/dev/null` and `GIT_ATTR_NOSYSTEM=1`, and the
mirror's `info/attributes` is empty, so only the commit's `.gitattributes`
decide a path's class, and two machines classify alike
(VAM-AREQ2) ☐ [VAM-M7](../milestones/2026-11-24-VCS-Activity-Metrics.milestones.org).
An attribute is set when
`check-attr` prints `set` or `true`; `linguist-vendored=false` does not
undo a vendored path component.

<a id="file-types"></a>

### File types

`file_type` is a closed set, mapped from the path by a versioned table in
code (`FILE_TYPE_MAP_VERSION = 2`, exported as
`ah_vcs_activity_info{file_type_map="2"}`). The match order is: the three
classes above; `documentation`; an exact file name; the lowercased last
extension; else `other`. A changed map bumps the version and recounts the
cached commits ([§ Computation and cost](#cost)). Version 2 is VAM-M6's
map (amended in VAM-M6, _Approved 2026-12-01 by ZK (the VAM-M6 amendments)._): its two generated names and the
`documentation` class change what a commit is counted as, so it is the map
version that moves, by this rule, and `counting_rules` stays `2`; a commit
cached under version 1 is read again at the next pass, which re-reads its
attributes with `linguist-documentation`. Exact names are compared without regard
to ASCII case (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr), so `Justfile` and `makefile`, which their
tools accept, are `build` like `justfile` and `Makefile`; the vendored
components are directory components (not the file name), as the badges'
`**/vendor/**` pathspecs match them.

| `file_type`                         | Extensions or names                                                                                                                                                                   |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rust`                              | `.rs`                                                                                                                                                                                 |
| `c`                                 | `.c`, `.h`                                                                                                                                                                            |
| `cpp`                               | `.cc`, `.cpp`, `.cxx`, `.hh`, `.hpp`, `.hxx`, `.ipp`                                                                                                                                  |
| `csharp`                            | `.cs`                                                                                                                                                                                 |
| `go`                                | `.go`                                                                                                                                                                                 |
| `java`                              | `.java`                                                                                                                                                                               |
| `kotlin`                            | `.kt`, `.kts`                                                                                                                                                                         |
| `scala`                             | `.scala`, `.sc`                                                                                                                                                                       |
| `swift`                             | `.swift`                                                                                                                                                                              |
| `objective_c`                       | `.m`, `.mm`                                                                                                                                                                           |
| `python`                            | `.py`, `.pyi`                                                                                                                                                                         |
| `ruby`                              | `.rb`                                                                                                                                                                                 |
| `php`                               | `.php`                                                                                                                                                                                |
| `javascript`                        | `.js`, `.mjs`, `.cjs`, `.jsx`                                                                                                                                                         |
| `typescript`                        | `.ts`, `.tsx`, `.mts`, `.cts`                                                                                                                                                         |
| `nim`                               | `.nim`, `.nims`, `.nimble`                                                                                                                                                            |
| `zig`                               | `.zig`                                                                                                                                                                                |
| `haskell`                           | `.hs`                                                                                                                                                                                 |
| `ocaml`                             | `.ml`, `.mli`                                                                                                                                                                         |
| `elixir`                            | `.ex`, `.exs`                                                                                                                                                                         |
| `erlang`                            | `.erl`, `.hrl`                                                                                                                                                                        |
| `lua`                               | `.lua`                                                                                                                                                                                |
| `dart`                              | `.dart`                                                                                                                                                                               |
| `r`                                 | `.r`                                                                                                                                                                                  |
| `julia`                             | `.jl`                                                                                                                                                                                 |
| `solidity`                          | `.sol`                                                                                                                                                                                |
| `shell`                             | `.sh`, `.bash`, `.zsh`, `.fish`                                                                                                                                                       |
| `powershell`                        | `.ps1`, `.psm1`                                                                                                                                                                       |
| `sql`                               | `.sql`                                                                                                                                                                                |
| `nix`                               | `.nix`                                                                                                                                                                                |
| `html`                              | `.html`, `.htm`                                                                                                                                                                       |
| `css`                               | `.css`, `.scss`, `.sass`, `.less`                                                                                                                                                     |
| `vue`, `svelte`                     | `.vue`; `.svelte`                                                                                                                                                                     |
| `json`                              | `.json`, `.jsonc`, `.json5`                                                                                                                                                           |
| `yaml`                              | `.yml`, `.yaml`                                                                                                                                                                       |
| `toml`                              | `.toml`                                                                                                                                                                               |
| `xml`                               | `.xml`, `.xsd`, `.xsl`, `.plist`                                                                                                                                                      |
| `ini`                               | `.ini`, `.cfg`, `.conf`, `.properties`, `.env`                                                                                                                                        |
| `protobuf`                          | `.proto`                                                                                                                                                                              |
| `graphql`                           | `.graphql`, `.gql`                                                                                                                                                                    |
| `terraform`                         | `.tf`, `.tfvars`, `.hcl`                                                                                                                                                              |
| `csv`                               | `.csv`, `.tsv`                                                                                                                                                                        |
| `build`                             | `Makefile`, `GNUmakefile`, `.mk`, `CMakeLists.txt`, `.cmake`, `justfile`, `BUILD`, `BUILD.bazel`, `WORKSPACE`, `.bzl`, `meson.build`, `build.gradle`, `build.gradle.kts`, `repro.nim` |
| `dockerfile`                        | `Dockerfile`, `Containerfile`, `.dockerfile`                                                                                                                                          |
| `markdown`                          | `.md`, `.markdown`, `.mdx`                                                                                                                                                            |
| `org`                               | `.org`                                                                                                                                                                                |
| `rst`, `asciidoc`                   | `.rst`; `.adoc`, `.asciidoc`                                                                                                                                                          |
| `tex`                               | `.tex`                                                                                                                                                                                |
| `text`                              | `.txt`                                                                                                                                                                                |
| `notebook`                          | `.ipynb`                                                                                                                                                                              |
| `svg`                               | `.svg`                                                                                                                                                                                |
| `vendored`, `generated`, `lockfile` | the classes above                                                                                                                                                                     |
| `documentation`                     | paths marked `linguist-documentation` (VAM-M6)                                                                                                                                        |
| `other`                             | everything else (binary formats have no lines whatever their type)                                                                                                                    |

That is 58 values (57 before VAM-M6). Exact names win over extensions (`build.gradle.kts` is
`build`, not `kotlin`). The mapping is deliberately coarse: it groups what a
dashboard groups, not what a linguist distinguishes.

<a id="identity"></a>

## Author identity

`Serves: VAM-AREQ5`

### Features

| Kind            | Value (normalized)                                                                                                                                                                                                                                                                                                                                                                          | Source                                                                                                                                                           | Milestone |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| `email`         | the author email (`%ae`), trimmed and lowercased                                                                                                                                                                                                                                                                                                                                            | the commit; after `.mailmap` (below)                                                                                                                             | VAM-M1    |
| `forge_account` | `github:<numeric id>` (and the login, kept as display data). A GitHub no-reply address `<id>+<login>@users.noreply.github.com` yields it with no API call (<https://docs.github.com/en/account-and-profile/setting-up-and-managing-your-personal-account-on-github/managing-email-preferences/setting-your-commit-email-address>); GitLab's `<id>-<username>@users.noreply.<host>` likewise | the commit's email; the forge import                                                                                                                             | VAM-M3    |
| `openpgp_key`   | the signing key's v4 fingerprint (40 hex) or, when the signature carries only an issuer key id, that id (16 hex), which matches the last 16 hex of a fingerprint                                                                                                                                                                                                                            | the commit's `gpgsig` header (`git cat-file commit`), the Issuer Fingerprint or Issuer Key ID subpacket (<https://www.rfc-editor.org/rfc/rfc9580#section-5.2.3>) | VAM-M3    |
| `ssh_key`       | the signing key's `SHA256:` fingerprint                                                                                                                                                                                                                                                                                                                                                     | the commit's SSH signature, whose blob carries the public key (<https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.sshsig>)                        | VAM-M3    |

Signatures are **parsed, not verified**: the daemon runs no `gpg` or
`ssh-keygen` (no external program, no keyring, no prompt). An unverified
signature's key id is a claim of the same strength as an email, and no
signature is ever verified ([Q4](#q4)). The author
name (`%an`) is not a feature: names collide (two "Alex"es) and one person
writes theirs several ways. Committer email and `Co-authored-by:` trailers
are not features of the author in this version: only the author is
credited, and a separate `ah_vcs_coauthor_commits` gauge may come later
([Q7](#q7), decided 2026-11-26).

As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr):

- **Reading the signature.** The signature is the commit object's `gpgsig`
  header (`gpgsig-sha256` in a SHA-256 repository). It is read for a batch
  of commits with one `git log --pretty=raw --no-show-signature` (and
  `--no-walk=unsorted`) through `MirrorReader`, since `--pretty=raw` prints
  the stored headers (<https://git-scm.com/docs/pretty-formats>), and not one
  `cat-file` per commit. A `mergetag` header's embedded tag signature is the
  tag's and is not read. `--no-show-signature` keeps a user's
  `log.showSignature = true` from running a signature program; the patch-id
  read's shared options (`MIRROR_PATCH_LOG_OPTIONS`) gain it too, because
  without it that read ran `gpg` on every signed commit for such a user. An
  X.509 (`gpgsm`) signature yields no feature.
- **`openpgp_key`.** The value is uppercase hex. A version 6 signature's
  Issuer Fingerprint is 64 hex; a version 3 signature carries only its key
  id. Keys match by **key id**: the 16 hex digits a key id is, the last 16 of
  a v4 fingerprint, the first 16 of a v6 one
  (<https://www.rfc-editor.org/rfc/rfc9580#section-5.5.4>), so a signature
  carrying only an issuer key id finds a registered fingerprint, and a
  registered key id finds a signature's fingerprint. An 8-hex short key id is
  not accepted as a feature, because it is trivially forged.
- **`ssh_key`.** The fingerprint is `SHA256:` and the unpadded base64 of the
  SHA-256 of the public key blob the SSH signature carries, which is what
  `ssh-keygen -l` prints.
- **`forge_account`.** A GitLab no-reply address gives `gitlab:<id>` on
  gitlab.com and `gitlab:<host>:<id>` on another host, since ids of two
  GitLab instances are unrelated. GitHub's older `<login>@users.noreply.github.com`
  carries no id and gives no account. The accounts are read from the email
  both before and after `.mailmap`. The login an address carries is not
  kept. The `display` column of `vcs_author_features` is for VAM-M4's
  logins.

**`.mailmap`** is honoured as Git honours it
(<https://git-scm.com/docs/gitmailmap>): the `.mailmap` blob of the
repository's default-branch tip, read with `cat-file` and applied by the
consumer (a mirror has no work tree, and its `HEAD` is not the remote's
default branch), maps an author email to the canonical email before features
are resolved. The user's own `mailmap.file` is not read (it is per-checkout
configuration, and the daemon reads no checkout configuration except
transport keys, RSF § "Credentials").

### The registry

Local to the daemon (`ah-local-db`, beside the fetcher's tables). Machines
share it through a host-scope configuration file the user syncs; a hosted
registry per organization is a later spec ([Q8](#q8), decided 2026-11-26):

- `vcs_authors`: `author_key` (primary key), `display_name`, `source`
  (`config`, `self`, `cli`, `forge`), `created_at`.
- `vcs_author_features`: `(kind, value)` (primary key), `author_key`,
  `source`, `observed_at`; a feature belongs to at most one author.

As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): the tables are
migration `20261127000100_vcs_activity_authors` (SQLite and PostgreSQL). Each
key leads with `org_id`, which holds the default tenant, as the report's does:
the registry spans the daemon's organizations. Both tables take the
**unserved** hosted posture of the commit cache. `vcs_author_features` also
has a nullable `display` column for a feature's display data (a forge login).
The tables hold only the **stored** sources, the CLI's rows (and VAM-M4's
`forge` rows). The configuration and self sources are read from where they
live, the host files and the user's global Git configuration, each time the
registry is built: at every pass and in every `ah vcs-activity authors`
command. They are never copied into the tables, so an edit there takes effect
at once and leaves no stale row. `author_key` has no foreign key, because a
CLI row may name a configured author.

Sources, highest precedence first:

1. **Configuration** (`[vcs-activity-metrics.authors.<key>]` with `emails`,
   `openpgp-keys`, `ssh-keys`, `forge-accounts`, `display-name`), in host
   files only. It suits a dotfiles-managed setup and wins every conflict.
2. **Self**: the daemon user's own `user.email` and `user.signingkey` from
   their global Git configuration, as author key `self` unless configured
   otherwise. Read once per pass, read-only.
3. **CLI**: `ah vcs-activity authors add|link|unlink`.
4. **Forge import** (VAM-M4, below).

As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr):

- **Configuration.** Layers merge author by author: a higher file's
  `authors.<key>` table replaces a lower file's table of the same key whole.
  A feature that two configured authors name is refused at validation, an
  OpenPGP key by its key id. Accepted forms are in
  [Configuration.md](Configuration.md) § "`[vcs-activity-metrics]` Section".
- **Self.** The values are read with `git config --global --includes --get`
  (`--type=path` for the key), with the fetcher's Git and environment.
  "Unless configured otherwise" means that a self feature a configured
  author already names stays that author's. `user.signingkey` names an SSH
  key in one of four ways: a `key::` literal, a public key line, the
  absolute path of a public key file, or the path of a private key whose
  `.pub` file lies beside it. It names an OpenPGP key as a fingerprint or
  16-hex key id. A user id (`Name <email>`) names no key without running
  `gpg`, and a relative path names no file, so neither is a feature.
- **CLI.** `add [<key>] [--display-name] [--email|--ssh-key|--openpgp-key|--forge-account …]`
  declares an author and links what it names. Without a key, the key is
  derived from the first `--email`. A key the configuration declares is
  refused. `link <key> …` links features to a registered author. A feature
  the configuration or the self source assigns to another author is refused,
  because the higher source would win. One the CLI stored for another author
  moves, and the move is printed. `unlink …` removes the CLI's rows and
  refuses a feature only a higher source assigns, naming where to change it.
  `list` prints the registry as a pass builds it, each feature with its
  source. The writes open the daemon's database directly, opening and
  migrating it as commands do when no daemon performs the write. The daemon
  reads the stored rows at its next pass. `list` and `conflicts` open the
  database read-only.

**Resolution.** A commit's features are looked up in the order `ssh_key`,
`openpgp_key`, `forge_account`, `email`; the first that belongs to an author
decides. Every feature is an unchecked claim, so the order breaks ties
between claims of equal strength and does not rank their trust: a key id
names the holder of one key, while one email can be shared by several
people (a team address) and is typed by hand. When two features of
one commit belong to different authors, the first decides and the commit is
counted in `ah_vcs_activity_identity_conflicts`; `ah vcs-activity authors
conflicts` lists them. A feature that two sources assign to different authors
goes to the higher source.

As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): the conflict
count covers every counted commit, each change's representative and each
merge, whether or not its author is exported. The pass's local report keeps
the count and lists at most 1,000 of the commits (repository, commit id, the
two authors and the features that named them). It never exports them.
`ah vcs-activity authors conflicts` prints them, and also every feature that a
lower source assigned to another author than a higher source did (a CLI link
the configuration overrides).

**Label value.** A registered author's label is their `author_key`: 1 to 64
characters of `[a-z0-9._-]`, chosen by the user (configuration or CLI) or
derived from the primary email's local part with a numeric suffix on
collision. As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): a key
is derived only when `ah vcs-activity authors add` is given no key, from its
first `--email`. Every character outside the set becomes `-`, the result is cut
to 64 characters, and the suffix is `-2`, `-3`, and so on. A registered
author's key is subject to `include-authors` and `exclude-authors` like any
label. An unregistered author is labelled per `unresolved-authors`:
`email` (the default, the normalized email; an email with characters outside
the RFC 5322 `atext` set, `@` and `.` is labelled `_invalid`), `other` (the
one label `_unresolved`), or `drop` (not exported). Every label value is at
most 254 bytes.

### Forge import (VAM-M4)

Automatic, as VAM-3 directs, and off until the user turns it on
(`forge-import = true`). It reads identity data only, never activity:

| Forge  | What                                                                                     | API                                                                                                                                                                                                           |
| ------ | ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GitHub | the account of a commit's author (`author.login`, `author.id`), for emails not yet known | `GET /repos/{owner}/{repo}/commits/{sha}` (<https://docs.github.com/en/rest/commits/commits>), one sample commit per unknown email, or the GraphQL `history` connection's `author.user`, in batches           |
| GitHub | a known account's public signing keys                                                    | `GET /users/{username}/gpg_keys`, `GET /users/{username}/ssh_signing_keys` (<https://docs.github.com/en/rest/users/gpg-keys>, <https://docs.github.com/en/rest/users/ssh-signing-keys>); no credential needed |
| GitHub | the user's own verified emails                                                           | `GET /user/emails` (<https://docs.github.com/en/rest/users/emails>), the `user:email` scope                                                                                                                   |
| GitLab | the same three                                                                           | `GET /projects/:id/repository/commits/:sha`, `GET /users/:id/gpg_keys`, `GET /users/:id/keys`, `GET /user/emails` (<https://docs.gitlab.com/ee/api/users.html>)                                               |

When: once a day, and when a pass finds an unknown email in a repository on
a supported forge; bounded per run (100 requests per forge by default),
honouring the forge's rate-limit headers. The credential is a dedicated token
reference in host configuration (an environment variable or file, as
`[telemetry.otel]` credentials are); the `gh` / `glab` CLI's token is not
reused, and requests are unauthenticated where the API allows ([Q5](#q5),
decided 2026-11-26). A team's central import belongs to the later hosted
registry ([Q8](#q8)). Imported features
are source `forge`, the lowest precedence: they never override what the user
configured.

As implemented (amended in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr):

- **Which forges.** github.com and gitlab.com, chosen by the host of the
  repository's canonical form. A GitLab account of another host
  (`gitlab:<host>:<id>`) and GitHub Enterprise are not imported in this
  version. Each forge's API base URL is a host key
  (`forge-import-github-api-url`, `forge-import-gitlab-api-url`), for a proxy
  and so the tests reach a local stand-in; it takes `https://`, or `http://`
  to a loopback host only.
- **GitLab commit authors.** GitLab's commit response
  (`GET /projects/:id/repository/commits/:sha`) carries `author_name` and
  `author_email` but no account, so it cannot name one. An unknown email on
  gitlab.com is looked up with `GET /users?search=<email>`
  (<https://docs.gitlab.com/api/users/#list-users>), which matches a user's
  public email, and an account is taken only when exactly one user is
  returned. GitHub's commit author is the `author` of
  `GET /repos/{owner}/{repo}/commits/{sha}` for the email's sample commit,
  which is the first counted commit seen with it. The GraphQL form is not
  used. A no-reply address names its account with no request at all.
- **The user's own verified emails** are those GitHub's `GET /user/emails`
  marks `verified` and those GitLab's `GET /user/emails` gives a
  `confirmed_at`. They are asked only with a token, with the token's account
  (`GET /user`). They go to the author that already owns that account or one
  of the emails (a configured `forge-accounts` entry, say), and otherwise to
  `self`.
- **Keys.** The import reads the keys of every account of the forge that the
  registry knows, whatever source named it. GitHub is read with
  `GET /users/{login}/gpg_keys` and `/ssh_signing_keys`. When no source
  recorded the login, it is read first with `GET /user/{id}`
  (<https://docs.github.com/en/rest/users/users#get-a-user-using-their-id>).
  GitLab is read with `GET /users/:id/gpg_keys` and `GET /users/:id/keys`.
  From GitHub, the OpenPGP features are the `key_id`s of the keys and
  subkeys that can sign and are not revoked. From GitLab, they are the
  fingerprints of each armored block's primary key and subkeys (v4 by
  SHA-1, v6 by SHA-256, RFC 9580 § 5.5.4), since GitLab lists only the block.
  SSH keys are recorded by fingerprint. A GitLab key whose `usage_type` is
  `auth` is skipped. One page of 100 is read. The import never removes a key
  it stored: a commit signed before a key was removed is still its owner's.
- **Authors.** An account no source owns becomes an author of source
  `forge`, its key derived from the login as `add` derives one from an email
  (§ "Label value"). An account a source already owns keeps its author. The
  email, the account (its `display` the login) and the keys are linked to
  that author. A feature a higher source assigns is not written. A row
  another source stored is never replaced (one `INSERT … ON CONFLICT … WHERE
source = 'forge'`), so a CLI link made meanwhile stands.
- **When.** Each pass is followed by an import run, which asks only what is
  due. The self lookup and each account's keys are asked once a day. An
  unknown email is asked when a pass first finds it, and again after 30 days
  if the forge named no account. The most active emails are asked first. A run
  that stored a feature calls for another pass. What was asked and when is
  kept in `vcs_forge_lookups` (migration `20261127000200`, the unserved
  hosted posture), so the cadence survives a daemon restart. A request that
  was not answered is not recorded.
- **Bounds and stops.** `forge-import-max-requests` (default 100, at most 5000) bounds the requests of one run, per forge. A run of a forge stops in
  four cases: when a response reports no requests remaining
  (`x-ratelimit-remaining: 0` on GitHub, `RateLimit-Remaining: 0` on GitLab),
  on a 429, and on a 403 carrying either that header or `Retry-After`. Nothing
  is then sent to that forge before its reset time (`x-ratelimit-reset`,
  `RateLimit-Reset`, else `Retry-After`, else 60 s, at most a day). The rest
  time is kept in memory, so after a restart one request learns it again. A
  transport error, a 5xx, a refused token (401) or an unparsable answer also
  stops the forge's run. Requests time out after 10 s, answers are read up to
  4 MiB, and redirects are not followed.
- **The token** (Q5). It is named by `forge-import-<forge>-token-env` or
  `-token-file` (one of the two; see
  [Configuration.md](Configuration.md) § "`[vcs-activity-metrics]` Section").
  It is read at each run, so a rotated token takes effect at the next one. A
  token that cannot be read stops the forge's run instead of running it
  unauthenticated, which would record a private repository's authors as
  unknown. "Unauthenticated where the API allows" means three things. The
  keys requests never carry the token. The self requests always do. The
  commit and user lookups carry it when one is configured, since the
  repository may be private. The token travels only in a header marked
  sensitive: GitHub's `Authorization: Bearer`, GitLab's `PRIVATE-TOKEN`. It
  appears in no log or error, and neither do a URL, an email or a login.
- **Verification** ([Q4](#q4), decided 2026-11-29 by operator, relayed by
  fm-mgr): never. The imported keys are matched exactly as configured ones
  are (OpenPGP by key id, SSH by fingerprint), and a signature stays a
  parsed claim.
- **Where.** The import runs in the VCS activity consumer, so a multi-tenant
  server never runs it. Such a server also refuses `forge-import = true`.

<a id="series"></a>

## Series

`Serves: VAM-AREQ1, VAM-AREQ2, VAM-AREQ3, VAM-AREQ6`

Names follow <https://prometheus.io/docs/practices/naming/>
([Fleet-Observability.md](Fleet-Observability.md) §5). Each OTel instrument
is a gauge (`InstrumentKind::Gauge`, integer points); a Prometheus backend
receiving OTLP names it as the second column
(<https://prometheus.io/docs/guides/opentelemetry/>: dots become underscores,
a braced unit such as `{commit}` adds no suffix, `s` adds `_seconds`, and only
monotonic sums get `_total`). The FOBS-M8 scrape renders the same names.

| Prometheus                                    | OTel instrument (unit)                            | Labels                                            | Value                                                                                          |
| --------------------------------------------- | ------------------------------------------------- | ------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `ah_vcs_author_commits`                       | `ah.vcs.author.commits` (`{commit}`)              | `repo`, `author`, `window`                        | Changes (non-merge) whose representative is the author's, in `repo`, authored in the window    |
| `ah_vcs_author_lines`                         | `ah.vcs.author.lines` (`{line}`)                  | `repo`, `author`, `file_type`, `change`, `window` | Lines of those changes; `change` is `added`, `removed` or `edited`                             |
| `ah_vcs_author_merges`                        | `ah.vcs.author.merges` (`{commit}`)               | `repo`, `author`, `window`                        | Merge commits authored in the window, deduplicated by commit id (merges have no patch id)      |
| `ah_vcs_activity_info`                        | `ah.vcs.activity.info` (`{info}`)                 | `file_type_map`, `counting_rules`                 | `1`; the versions of the file-type map and of these counting rules                             |
| `ah_vcs_activity_pending_commits`             | `ah.vcs.activity.pending_commits` (`{commit}`)    | `reason` (`backlog`, `blob_unavailable`)          | Commits in the 90-day window not yet counted; non-zero means the other series are lower bounds |
| `ah_vcs_activity_skipped_commits`             | `ah.vcs.activity.skipped_commits` (`{commit}`)    | `reason` (`diff_too_large`, `future_date`)        | Commits in the window counted without lines (`diff_too_large`) or not at all (`future_date`)   |
| `ah_vcs_activity_identity_conflicts`          | `ah.vcs.activity.identity_conflicts` (`{commit}`) | —                                                 | Counted commits whose features named two authors                                               |
| `ah_vcs_activity_series_dropped`              | `ah.vcs.activity.series_dropped` (`{series}`)     | —                                                 | Series not exported at the last pass because of `max-series`                                   |
| `ah_vcs_activity_last_pass_timestamp_seconds` | `ah.vcs.activity.last_pass_timestamp` (`s`)       | —                                                 | Unix time of the last completed pass                                                           |

The info gauge's unit is the annotation `{info}`, not `1` (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): a
Prometheus backend receiving OTLP appends `_ratio` to a gauge whose unit is `1`,
which would name it `ah_vcs_activity_info_ratio`; an annotation adds no suffix.

**Label names are the same on every surface.** The attributes are named
`repo`, `author`, `file_type`, `change` and `window`, not `ah.vcs.repo`: a
Prometheus backend would turn a dotted attribute into `ah_vcs_repo`, and the
FOBS-M8 scrape would print `repo`, so one PromQL query would not fit both
(FOBS-AREQ3: "the same metric reads the same value through each enabled
surface"). OpenTelemetry's VCS semantic conventions (`vcs.repository.*`)
describe a repository event, not an aggregate; they are not used.

**Labels are not free text** (Fleet-Observability §5). `repo` is a canonical
form (`host/path`, lowercase), `author` an author key or a normalized email,
`file_type`, `change` and `window` closed sets. They are private data
([§ Privacy](#privacy)).

**Zeros.** A `(repo, author)` pair with no change in a window is exported at
0 for that window while it has a change in the 90-day window, so every pair
has all three windows; a pair with nothing in 90 days is retired (its series
are exported at 0 once, then no longer). `ah_vcs_author_lines` has a series
only for the `(file_type, change)` combinations the pair has in 90 days. As
implemented (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): every per-author series the OTLP export recorded
before and the report no longer holds is retired this way, whatever the reason
(nothing in 90 days, a `(file_type, change)` the pair no longer has, an author
newly excluded, a pair dropped by `max-series`); the exporter sends the 0 and then
forgets the series (`TelemetryEmitter::retire_metric`,
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
§ "Exporter Pipeline").

**Freshness.** Every exported series is recorded again every
`refresh-interval` (60 s) even when unchanged. The ah-otel `MetricStore`
exports only series marked changed (`take_changed`), and a Prometheus-style
backend stops returning a series it has had no sample for in its lookback
window (five minutes by default,
<https://prometheus.io/docs/prometheus/latest/querying/basics/#staleness>),
so a gauge recorded once would vanish from dashboards. As implemented
(amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the consumer records each pass's report at once and records the
last report again on a `refresh-interval` timer, only while it exports.

### Cardinality

For `P` active `(repo, author)` pairs (a change in 90 days) touching on
average `T` file types with `C ≤ 3` change kinds each:

`series ≈ 3 windows × P × (2 + T × C)` (commits and merges, then lines),
plus 8 fixed series.

| Case                                       | `P`   | `T`, `C` | Series  |
| ------------------------------------------ | ----- | -------- | ------- |
| Solo developer, 10 repositories            | 10    | 4, 3     | 420     |
| Small team view, 30 repositories × 8       | 240   | 6, 3     | 14,400  |
| A busy monorepo, 1 repository × 150 people | 150   | 5, 3     | 7,650   |
| Hundreds of repositories, 100 × 20         | 2,000 | 6, 3     | 120,000 |

The default `max-series` is **20,000**, which covers the second case with
room, and the operator's expectation ("most developers won't work on hundreds
of repositories"). At the bound, whole pairs are dropped, never single
series, so every exported pair's totals stay whole: pairs are ranked by their
90-day lines (all kinds), then commits, then `(repo, author)` in byte order,
and pairs are exported in that order while their series fit. Every machine
computing the same pairs drops the same ones. The series not exported are
`ah_vcs_activity_series_dropped`, and `ah vcs-activity status` names the
dropped pairs. As implemented (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): "while their series fit" stops
at the first pair that does not fit, and that pair and every pair after it are
dropped, so a smaller, less active pair never takes the place of a more active
one; "90-day lines" and "commits" are the pair's `window="90d"` values of
`ah_vcs_author_lines` (every file type and kind) and `ah_vcs_author_commits`;
`max-series` counts the per-author series (commits, lines, merges), not the 8
fixed ones. The bound, `unresolved-authors`, `include-authors` and
`exclude-authors` apply in the pass, so the local report (`ah vcs-activity
show`) holds exactly the series the export surfaces carry.

The daemon's exporter keeps at most `max_queue_size` series
(`MetricStore::new(settings.max_queue_size)`, `crates/ah-otel/src/pipeline.rs`,
4096 by default), shared by every instrument of the pipeline. VAM-M2
therefore gives this consumer its own series budget in the pipeline
(`max-series` on top of `max_queue_size`), so its series cannot crowd out the
daemon's own metrics or the reverse. As implemented (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the
budget (`ah-vcs-activity`) is `max-series` plus the 8 fixed series, and a
retiring series counts against no limit.

<a id="grafana"></a>

### Grafana recipes

Each daemon exports under its own `instance` (VAM-M2 sets the OTLP resource
attribute `service.instance.id`, which Prometheus maps to `instance`; the
daemon's resource carried only `service.name` and
`deployment.environment.name` before, `resource()` in
`crates/ah-otel/src/pipeline.rs`). As implemented (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the id is the
host's device id (`ah_device_id`, per host and OS user, so one per user's
daemon, stable across restarts; a hash that names neither the host nor the
user), and a daemon that cannot derive it exports without one (logged). The same series from two machines, or from
two teammates' daemons mirroring the same remotes, are equal or one is a
lower bound of the other (one is behind by a fetch), so `max` across
instances is the deduplicated value. Then `sum` over any label is a total,
because a change is in exactly one series per window. A daemon that mirrors
only some remotes of a family can choose another `repo` for the same change
([§ Counting rules](#counting-rules): a fork-only daemon counts it under the
fork, an upstream-only one under the upstream), and the `sum` then counts it
once per `repo`. Both hold only among daemons that name authors alike: the same author table,
and no daemon's `self` standing for a person another daemon names by key
(each person configures their own identity under the shared key). Daemons
that name one person differently export the same change under two `author`
labels, and the `sum` counts it once per label.

```promql
# Commits per author in the last 30 days, all repositories
sum by (author) (max without (instance, job) (ah_vcs_author_commits{window="30d"}))

# Lines per file type for one author, numstat-style "added" (added + edited)
sum by (file_type) (
  max without (instance, job) (ah_vcs_author_lines{window="30d", author="alice", change=~"added|edited"})
)

# Hand-written lines only, per repository
sum by (repo) (
  max without (instance, job) (ah_vcs_author_lines{window="7d", file_type!~"generated|vendored|lockfile"})
)
```

Recording rules (shipped with the dashboard in VAM-M2, checked by
`promtool test rules`) make every panel a lookup. As implemented
(amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the rules, the dashboard and a guide are public documentation in
`docs/guides/vcs-activity/` (`recording-rules.yaml`, `grafana-dashboard.json`)
and `docs/guides/vcs-activity-metrics.md`; the rules test is
`tests/vcs-activity/recording_rules_test.yaml`:

```yaml
groups:
  - name: ah_vcs_activity
    interval: 5m
    rules:
      - record: ah_vcs:author_commits:dedup
        expr: max without (instance, job) (ah_vcs_author_commits)
      - record: ah_vcs:author_lines:dedup
        expr: max without (instance, job) (ah_vcs_author_lines)
      - record: ah_vcs:author_lines_by_type:sum
        expr: sum by (author, file_type, change, window) (ah_vcs:author_lines:dedup)
```

A user who wants per-day history graphs it from these gauges over time
(`ah_vcs:author_commits:dedup{window="7d"}` is a seven-day moving total);
the gauges are not counters, so `rate()` and `increase()` do not apply.

<a id="cost"></a>

## Computation and cost

`Serves: VAM-AREQ6, VAM-AREQ8`

**Where.** A fetcher consumer in the daemon and in a single-tenant server
(the same binary), started beside the badge merge detector, the pattern of
[Repository-State-Fetcher.md § Badge merge detection](Repository-State-Fetcher.md#badge-merge-detection-public-telemetry-badges-m6-the-periodic-detector).
A multi-tenant server never runs it, and refuses to start with
`vcs-activity-metrics.enabled = true` (the rule RSF applies to
`mirror-location = "reprobuild-clones"`), until a hosted design exists.

**When.** A pass runs on a `RemoteChanged` of a counted remote (coalesced,
at most one pass per `min-pass-interval`, 5 minutes by default), at start,
when the receiver lagged, and at least hourly so the windows slide even when
no remote changes. The windows are anchored at the pass's `now` and use
`BadgeWindow` (`[now − N × 86 400 s, now]`,
`ah_domain_types::telemetry_badge`). Recomputing at each pass, not daily,
avoids a daily step in every graph ([Q3](#q3), decided 2026-11-26: the
three windows, recomputed per pass; `1d` revisited after use).

**Incremental.** Per commit, the consumer caches what it read, keyed by
commit id and the two versions of `ah_vcs_activity_info`: author email and
date, signing-key feature, parents count, patch-id digest, message digest,
and lines per `(file_type, change)`. As implemented (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the
cache (`vcs_activity_commits`, migration `20261126001300`) also keeps the
author name (`%an`), read only to match a `.mailmap` entry that names the
commit's author (gitmailmap's fourth form) and never counted or exported;
the signing-key feature waits for VAM-M3 (as implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): migration
`20261127000100` adds `signing_key_kind` and `signing_key`, and the counting
rules version is now 2, because attribution goes through the registry; a row
read under version 1 has no signing key and is read again). A second table,
`vcs_activity_reports`, keeps the last pass's report (the series, backlog,
skips and per-remote status), which `ah vcs-activity show` and `status`
read from the daemon's database read-only, so the local report is exactly
what the pass computed. Both tables take the **unserved** hosted posture
(`UNSERVED_TENANT_TABLES`: the tenant floor with no serving authority),
not the fetcher tables' background-login posture, because no hosted path
runs the consumer. A commit is diffed once over its life in
the cache; the cache drops a commit whose author date is older than 91 days
or that no counted tip has reached for 7 days. Per pass:

1. For each counted remote whose model `generation` changed, walk its tips
   (rule 4 of "Which commits") and store the reachable set.
2. Read the uncached commits, newest first, at most `max-commits-per-pass`
   (2,000) per pass, in batches of at most 200 commits per process; the rest
   are `reason="backlog"`.
3. Recompute families, changes, representatives and the gauges from the
   cache (in memory: a 90-day window of a few thousand commits per
   repository), then record the series.

**Blobs.** Line counts and patch ids need blobs; daemon-owned mirrors are
blob-less (RSF § "Daemon-owned mirrors"). As the badge detector does, each
read uses a checkout mapped to the remote as a transient alternate when one
exists, so blobs the user already has are read locally, and allows the
reader's lazy fetch for the rest (`MirrorReader::fetching_missing_objects`,
under the mirror's lock). The cost is bounded by the 90-day window: once, at
first enablement, the blobs of every file changed in 90 days of every
branch; afterwards only new commits. Lazily fetched blobs stay in the mirror
(RSF: a blob-less mirror's repack keeps every object fetched from the
promisor), which is disk the user pays for this feature; `ah vcs-activity
status` reports it per mirror (as implemented (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the size of a
daemon-owned mirror's object store, an upper bound of that cost; none for
a Reprobuild pool, whose objects are Reprobuild's). A commit whose blobs cannot be read (offline,
`auth_required`) is `reason="blob_unavailable"` and retried at the next pass.

**Reprobuild pools.** A pool is read under RSF's rules 5 and 7 unchanged: the
lazy fetch takes the pool's lock, declares
`-c remote.origin.partialclonefilter=blob:none` on the command line, and is
limited to 60 s per process, which is why batches are bounded. A batch that
cannot take the lock is deferred to the next pass, not failed.

**Priority.** Every Git process runs at the fetcher's reduced priority
(RSF § "Scheduling, limits, failure and offline", "Priority"), and passes do
not count as daemon activity for idle shutdown.

<a id="where-exported"></a>

## Where the series are exported

`Serves: VAM-AREQ9`

What exists (read on `origin/agents` at `1195c3434a`, 2026-11-24):

- `crates/ah-otel/src/metrics.rs`: an in-process OTLP metrics store
  (cumulative `Counter`, `Gauge`, `Histogram`; a `max_series` bound counted as
  `ah.otel.exporter.dropped_items{ah.otel.signal="metrics"}`; exemplars), used
  by the recorder and the LLM proxy.
- The daemon runs a host-table exporter, `ah_cli::telemetry::DaemonTelemetry`
  (`crates/ah-cli/src/telemetry.rs`), from the host's own `[telemetry.otel]`
  layers ([OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
  § "Exporter Lifecycle", "Daemon"). The REST server's campaign exporters
  (`crates/ah-rest-server/src/campaign_telemetry.rs`) are started per
  session's own table and must not carry host data: "one repository's
  campaign must not reach the collector another repository (or the host)
  configured". **These series go through `DaemonTelemetry`**, never a
  session's table.
- The LLM proxy serves a Prometheus `/metrics` page; a node-exporter textfile
  writer exists (`crates/ah-macos-install-check/src/metrics.rs`).
- The daemon's own Prometheus `/metrics` is planned in FOBS-M8
  ([Fleet-Observability.md](Fleet-Observability.md) §5.1: `ah daemon
metrics`, `prometheus.listen`, `otlp = true` under
  `[observability.metrics]`).

The surface (VAM-4, decided 2026-11-26 by operator, relayed by fm-mgr, as
[Q11](#q11) recommended):

1. **OTLP** (VAM-M2): instruments declared as `const Instrument`s in the
   consumer's crate and recorded through the daemon's `TelemetryEmitter`, so
   every attribute passes `scrub_metric_attributes`. A label the scrubber
   would change (a redaction would merge distinct series) makes the consumer
   drop that pair and count it in `ah_vcs_activity_series_dropped`; the
   inputs are not secrets, so this is expected never to happen and is tested.
   As implemented (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the instruments are in `ah-vcs-activity`
   (`export`), the crate of the counting engine, and the consumer in
   `ah-rest-server` records through them; the check runs on the bounded report,
   so a pair the scrubber drops frees no room for another, and its series are
   added to the exported `ah_vcs_activity_series_dropped` (the local report,
   which knows no shield, does not count them). The daemon hands the consumer
   its host emitter (`DaemonTelemetry::emitter`, the recorder's shield) through
   the server configuration; with `export = ["otlp"]` and no `[telemetry.otel]`
   exporter on the host, nothing is exported (logged).
2. **Prometheus** (VAM-M5, after FOBS-M8): the FOBS renderer gains these
   families when `vcs-activity-metrics.export` includes `prometheus`, served
   by the surfaces of §5.1 (`ah daemon metrics` always; the listener when
   `prometheus.listen` is set). These series are not part of FOBS §5's table,
   because they are user data rather than process health; they share its
   surface and naming rules only.
3. **Textfile alternative** (not planned): a user without either can run
   `ah vcs-activity show --format prometheus > <textfile dir>/ah_vcs.prom`
   from a timer; the command prints the exposition format the
   node-exporter textfile collector reads
   (<https://github.com/prometheus/node_exporter#textfile-collector>).

<a id="privacy"></a>

## Privacy and export controls

`Serves: VAM-AREQ7`

- **Off by default.** `enabled = false` computes nothing; `export = []`
  exports nothing even when counting is on (the local `ah vcs-activity`
  report still works). Turning export on is the user's act in a host-scope
  file. Counting itself also defaults off, and an author the registry does
  not resolve is exported under the `email` label ([Q10](#q10), decided
  2026-11-26).
- **What leaves, when exported:** aggregate counts with the labels of
  [§ Series](#series). Never a commit id, message, message digest, patch id,
  path, branch name, signing key or forge id. `author` is an email for an
  unregistered author under the default `unresolved-authors = "email"`; the
  user chooses `other` or `drop`, or registers the author under a key, to
  send no email.
- **RSF-AREQ5** keeps repository state on the machine except what a
  consumer's spec lets leave. This spec lets the series above leave, to the
  collector the user's own `[telemetry.otel]` names, and only that.
- **Narrowing:** `include-repos` and `exclude-repos` (canonical-form globs,
  RSF's glob syntax), `include-authors` and `exclude-authors` (globs on the
  author label). An excluded author's changes are not exported, and are still
  deduplicated against, so excluding someone never moves their work to
  another author.
- **Never public.** The consumer writes nothing to `badge_attributed_commits`,
  `badge_attributed_prs`, `ah-analytics` badge rollups or any endpoint of
  [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) § "HTTP Endpoints
  & Caching Contract". Its tables are its own.
- **Outbound Secret Shielding**
  ([OpenTelemetry-Observability-Export.md § Outbound Secret Shielding Guarantee](OpenTelemetry-Observability-Export.md#outbound-secret-shielding-guarantee)):
  every attribute passes the mandatory scrubber (above). A remote URL's user
  info is never part of a canonical form.
- **The forge import** sends the forge the repository and commit ids it asks
  about, which the forge already holds, through the user's own credential.

<a id="configuration"></a>

## Configuration

`Serves: VAM-AREQ6, VAM-AREQ7`

A new `[vcs-activity-metrics]` section, added to
[Configuration.md](Configuration.md) in VAM-M1. Every key is **`host`
scope**, process input not admitted
([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys),
proposed): the daemon computes one set of series for the whole host, so no
workspace or repository file may switch it on, widen what it exports or
point it elsewhere (CKS-AREQ3). Until CKS-M1 lands, the keys are read the way
`[repository-fetcher]` is (system, managed and user files only;
`TrustedScopesOnly`).

| Key                                         | Type                            | Default  | Purpose                                                                  |
| ------------------------------------------- | ------------------------------- | -------- | ------------------------------------------------------------------------ |
| `vcs-activity-metrics.enabled`              | bool                            | `false`  | Count at all (the local report included)                                 |
| `vcs-activity-metrics.export`               | array of `otlp` \| `prometheus` | `[]`     | Surfaces the series go to; `prometheus` is accepted once FOBS-M8 lands   |
| `vcs-activity-metrics.include-repos`        | array of globs                  | `["**"]` | Repositories counted (canonical form)                                    |
| `vcs-activity-metrics.exclude-repos`        | array of globs                  | `[]`     | Repositories never counted                                               |
| `vcs-activity-metrics.include-authors`      | array of globs                  | `["*"]`  | Author labels exported                                                   |
| `vcs-activity-metrics.exclude-authors`      | array of globs                  | `[]`     | Author labels never exported                                             |
| `vcs-activity-metrics.unresolved-authors`   | `email` \| `other` \| `drop`    | `email`  | Label of an author the registry does not know                            |
| `vcs-activity-metrics.max-series`           | integer ≥ 1                     | `20000`  | Series bound ([§ Cardinality](#cardinality))                             |
| `vcs-activity-metrics.max-commits-per-pass` | integer ≥ 1                     | `2000`   | Commits read per pass                                                    |
| `vcs-activity-metrics.min-pass-interval`    | duration                        | `5m`     | Least time between passes                                                |
| `vcs-activity-metrics.refresh-interval`     | duration                        | `60s`    | Re-recording interval of unchanged series (below the backend's lookback) |
| `vcs-activity-metrics.forge-import`         | bool                            | `false`  | VAM-M4's automatic import                                                |

As implemented in VAM-M1 (amended in VAM-M1, approved 2026-11-29 by operator, relayed by fm-mgr): the section reads `enabled`,
`include-repos`, `exclude-repos`, `max-commits-per-pass` (1 to 100000) and
`min-pass-interval` (at least `10s`), the keys the milestone lists; the
others arrive with the milestones that use them, and until then a file that
sets one is refused as an unknown key rather than silently ignored. A
malformed glob is refused, not dropped. As implemented in VAM-M2
(amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr): the section also reads `export`, `refresh-interval` (at least
`5s` and below `5m`, the backend's default lookback), `max-series` (at least
1), `unresolved-authors`, `include-authors` and `exclude-authors`, every one
`TrustedScopesOnly` like the rest; `export = ["prometheus"]` is refused (with
the textfile alternative named) until VAM-M5, and a repeated surface counts
once; the author globs match any character, `/` included (an email's local
part may hold one), over the label after `unresolved-authors` (so under `other`
they match `_unresolved`); `forge-import` and the `authors` tables are still
refused as unknown keys until VAM-M4 and VAM-M3. As implemented in VAM-M3
(amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): the section also reads the `authors`
tables, one templated `TrustedScopesOnly` key `vcs-activity-metrics.authors.*`
read from host files only. The author's fields are `display-name`, `emails`,
`openpgp-keys`, `ssh-keys` and `forge-accounts`, all optional; an unknown field
is refused, and so are a malformed value, an invalid author key and a feature
two configured authors both name. `forge-import` is still refused until
VAM-M4. As implemented in VAM-M4 (amended in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr), the section also reads `forge-import` and these keys, every
one `TrustedScopesOnly`. `forge-import-max-requests` takes 1 to 5000.
`forge-import-github-api-url` and `forge-import-gitlab-api-url` are checked
as § "Forge import" says. `forge-import-<forge>-token-env` and
`-token-file` take a variable name or an absolute (or `~/`) path, not both,
and a higher layer's pair replaces a lower layer's pair whole. The table row
the VAM-M0 text gave for the tables, below the paragraphs, is:

| Key                                  | Type                                                                          | Default | Purpose                           |
| ------------------------------------ | ----------------------------------------------------------------------------- | ------- | --------------------------------- |
| `vcs-activity-metrics.authors.<key>` | table: `display-name`, `emails`, `openpgp-keys`, `ssh-keys`, `forge-accounts` | none    | Authors declared in configuration |

The VAM-M4 keys (added in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr):

| Key                                                   | Type                      | Default                     | Purpose                                  |
| ----------------------------------------------------- | ------------------------- | --------------------------- | ---------------------------------------- |
| `vcs-activity-metrics.forge-import-max-requests`      | integer 1 to 5000         | `100`                       | Requests one import run sends each forge |
| `vcs-activity-metrics.forge-import-github-api-url`    | URL                       | `https://api.github.com`    | GitHub's API base URL                    |
| `vcs-activity-metrics.forge-import-github-token-env`  | environment variable name | none                        | The variable holding the GitHub token    |
| `vcs-activity-metrics.forge-import-github-token-file` | absolute or `~/` path     | none                        | The file holding the GitHub token        |
| `vcs-activity-metrics.forge-import-gitlab-api-url`    | URL                       | `https://gitlab.com/api/v4` | GitLab's API base URL                    |
| `vcs-activity-metrics.forge-import-gitlab-token-env`  | environment variable name | none                        | The variable holding the GitLab token    |
| `vcs-activity-metrics.forge-import-gitlab-token-file` | absolute or `~/` path     | none                        | The file holding the GitLab token        |

```toml
[vcs-activity-metrics]
enabled = true
export = ["otlp"]
exclude-repos = ["github.com/some-client/*"]
unresolved-authors = "other"

[vcs-activity-metrics.authors.zahary]
display-name = "Zahary"
emails = ["zahary@example.com", "12345+zah@users.noreply.github.com"]
ssh-keys = ["SHA256:…"]
```

## Relation to public telemetry badges

|                 | [Public telemetry badges](Public-Telemetry-Badges.md)                                  | VCS activity metrics                           |
| --------------- | -------------------------------------------------------------------------------------- | ---------------------------------------------- |
| What is counted | Commits an Agent Harbor session produced, proven by `.ahr` events (§ "Core Invariant") | Every author's commits in the mirrored history |
| Who             | The badge owner                                                                        | Every author, per author                       |
| Time            | `first_observed_at`                                                                    | Author date (VAM-1)                            |
| Audience        | Public SVG and JSON                                                                    | The user's own Grafana                         |
| Dedup           | Patch id, then message digest, per user and repository                                 | The same rules, per family, by author date     |
| Source          | Session events, the ledger                                                             | The fetcher's mirrors                          |

The two never feed each other. They share code (the patch-id read, the
digests, `fold_message_duplicates`, `BadgeWindow`) so the same change is
recognized the same way in both.

<a id="open"></a>

## Open Questions

Each question below was decided 2026-11-26 by operator, relayed by fm-mgr,
as its recommendation ("all recommendations accepted"), and the answers
are folded into the text above. The questions stay here with their options
as the record of what was weighed.

<a id="q1"></a>

> **Q1. The definition of "edited".**
>
> - Option A (proposed): per zero-context hunk,
>   `edited = min(removed, added)`, the rest added or removed. Cheap, deterministic, recovers numstat
>   exactly.
> - Option B: no `edited`; `added` and `removed` as numstat reports them.
>   Simpler, but loses the operator's third category.
> - Option C: pair lines inside a hunk by similarity (as `--word-diff` or
>   `diff-highlight` do) and call only similar pairs edited. Closer to
>   intuition, costlier, and two implementations disagree.
>
> Recommendation: A.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation, option A: `edited = min(removed, added)` per zero-context hunk.

<a id="q2"></a>

> **Q2. Generated, vendored and lock files.**
>
> - Option A (proposed): classify them as the file types `generated`,
>   `vendored` and `lockfile` and let dashboards exclude them.
> - Option B: drop their lines entirely (fewer series, information lost).
> - Option C: a separate boolean label (`generated="true"`), doubling the
>   lines series.
>
> Recommendation: A. Also open: whether the name-based `generated` list
> should grow (snapshots, `.snap`; `*.designer.cs`), and whether
> `linguist-documentation` deserves a class.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation, option A: classify them as the file types `generated`,
> `vendored` and `lockfile`. The two further points (growing the `generated`
> list, a class for `linguist-documentation`) had no recommendation and stay
> open.
>
> Decided 2026-11-29 by operator, relayed by fm-mgr: both. The name-based
> `generated` list gains `*.snap` and `*.designer.cs`, and a new file type
> `documentation` takes the paths `.gitattributes` marks
> `linguist-documentation`. ✓ Implemented in VAM-M6 as the file-type map
> version 2 (§ "Generated, vendored and lock files" and
> [§ File types](#file-types)).

<a id="q3"></a>

> **Q3. The window set and how windows slide.** Fixed `7d`, `30d`, `90d`
> (VAM-1), recomputed at each pass (at least hourly), proposed. Options: add
> `1d` (cheap) or `365d` (a year of blobs at first enablement); slide daily at
> midnight UTC instead (stable within a day, but every graph steps once a
> day). Recommendation: keep the three, recompute per pass, revisit `1d` after
> use.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: the three windows `7d`, `30d` and `90d`, recomputed
> at each pass; `1d` revisited after use.

<a id="q4"></a>

> **Q4. Verifying signatures.** Parsed key ids are claims. With the forge
> import's public keys, the daemon could verify (`ssh-keygen -Y verify`, an
> OpenPGP library) and rank a verified key above everything. Options: never
> verify (proposed for VAM-M3); verify when the public key is known (VAM-M4);
> count only verified keys. Recommendation: never in VAM-M3, decide with
> VAM-M4.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: no verification in VAM-M3; whether to verify is
> decided with VAM-M4.
>
> Decided 2026-11-29 by operator, relayed by fm-mgr: never verify. Key ids
> stay unchecked claims of the same strength as an email; no `gpg`,
> `ssh-keygen` or OpenPGP library is run or linked.

<a id="q5"></a>

> **Q5. Forge import credentials and scope.** Options: the forge integration
> credentials Agent Harbor already holds for badges' webhooks (GitHub App,
> GitLab integration, [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md)
> Core Invariant item 3); the user's `gh` / `glab` CLI token, read
> read-only; a dedicated token in the credential store. Scope: only the
> user's own emails need `user:email`; keys and commit authors of public
> repositories need no credential; private repositories need repository read.
> Also: whether a team imports once, centrally, into a hosted registry (Q8).
> Recommendation: a dedicated token reference in host configuration (an
> environment variable or file, as `[telemetry.otel]` credentials are), no
> reuse of the CLI's token, unauthenticated where the API allows.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: a dedicated token reference in host configuration, not
> the CLI's token, unauthenticated where the API allows.

<a id="q6"></a>

> **Q6. Commits that leave the reachable set.** Counting the current
> reachable state (proposed) drops a deleted unmerged branch's work. The
> alternative counts every commit ever observed reachable (a ledger like the
> badges'), which keeps that work but also counts every amended predecessor
> and makes the value depend on when each machine happened to fetch (machines
> stop agreeing, VAM-AREQ2). A middle option: keep commits observed on a
> branch for at least 24 hours. Recommendation: reachable state; revisit after
> use.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: count the current reachable state; revisit after
> use.

<a id="q7"></a>

> **Q7. Committers and co-authors.** Credit the author only (proposed), or
> also the committer, or split a commit among `Co-authored-by:` trailers
> (agents add these; splitting needs a fractional or duplicated count that
> breaks "each change once"). Recommendation: author only; a separate
> `ah_vcs_coauthor_commits` gauge later if wanted.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: credit the author only; a co-author gauge later if
> wanted.

<a id="q8"></a>

> **Q8. Where the registry lives.** Local to each daemon (proposed) means two
> machines with different registries label the same commit differently and
> `max` stops deduplicating it. Options: a host-scope configuration file the
> user syncs (dotfiles), which the proposal supports; a hosted registry per
> organization, synced to daemons. Recommendation: configuration now, hosted
> registry as a later spec.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: the registry in host configuration now, a hosted
> registry as a later spec.

<a id="q9"></a>

> **Q9. Controlling the agents' VCS setup (VAM-2).** What should Agent Harbor
> set for agent sessions so patch ids deduplicate: for example a hook or
> guidance against squash-rewriting already-pushed commits, a fixed
> `diff.algorithm`, or a commit-message trailer that survives rebases
> (`Change-Id:`, which the message digest keeps). This touches the agent
> launch specs and is not decided here. Recommendation: record it as a
> follow-up for the owner of the agents' Git configuration.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: a follow-up for the owner of the agents' Git
> configuration; this spec changes no agent setup.

<a id="q10"></a>

> **Q10. Export and counting defaults.** Proposed: counting off and export
> off by default, the `email` label for unresolved authors. Options: counting
> on by default with export off (the local report free for everyone, at the
> first-enablement blob cost); the `other` label by default (no email leaves
> unless the user registers authors). Recommendation: both off; `email`
> label, because a user who turned export on to see per-author numbers
> expects authors.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: counting and export both off by default; the `email`
> label for unresolved authors.

<a id="q11"></a>

> **Q11. The export surface default (VAM-4).** Proposed: OTLP through the
> daemon's host exporter from VAM-M2, Prometheus through FOBS-M8, the textfile
> as an alternative. Options: wait for FOBS-M8 and ship Prometheus only;
> write the textfile from the daemon. Recommendation: the proposal.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: OTLP through the daemon's host exporter from VAM-M2,
> Prometheus through FOBS-M8, the textfile as an alternative (VAM-4).

<a id="q12"></a>

> **Q12. Author date versus first sighting.** VAM-1 settles authored dates.
> Residual: an old commit rebased today keeps its old author date and, if
> older than 90 days, never counts; a commit with a future author date is
> skipped. The alternative is the fetcher's first sighting of the commit,
> which machines do not share. Recommendation: author date, as decided; the
> skip counts make the residue visible.
>
> Decided 2026-11-26 by operator, relayed by fm-mgr: the recommendation: the author date, as VAM-1 decided; the skip counts make
> the residue visible.

## Implementation

◐ VAM-M1 to VAM-M4 and VAM-M6 implemented in this layout; the rest is planned:

- `crates/ah-vcs-activity`: the counting engine (walk, families, changes,
  representatives, windows), the hunk parser, the file-type map, the
  signature and `.mailmap` parsers, the registry resolution, the instruments.
  As implemented (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): `identity` holds the
  signature and no-reply parsers, `registry` the sources and the resolution,
  and `authors` the CLI source's operations, which `ah-cli` calls. As
  implemented (amended in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr): `forge`
  is the forge import (`ForgeImporter`, reqwest), which the consumer in
  `ah-rest-server` runs after each pass, and `identity` also fingerprints an
  armored OpenPGP public key block.
- `ah-domain-types`: `fold_message_duplicates` generalized over a trait
  (VAM-M1); `BadgeWindow` reused as is.
- `ah-repository-fetcher`: `check-attr` added to `MirrorReader`'s read-only
  commands (VAM-M1).
- `ah-local-db`: the commit cache and the registry tables (SQLite and
  PostgreSQL migrations, hosted posture like the fetcher's tables; as
  implemented, the unserved posture, amended in VAM-M1 for the cache and in
  VAM-M3 for the registry, approved 2026-11-29 by operator, relayed by fm-mgr; `VcsAuthorStore`).
- `ah-rest-server`: the consumer started beside the badge detector; the
  multi-tenant refusal.
- `ah-otel`: `service.instance.id` on the resource, a per-producer series
  budget and series retirement (VAM-M2).
- `ah-cli`: `ah vcs-activity show|status|authors`, and the
  `[vcs-activity-metrics]` reader in `ah-config-types`.

## Key Integration Tests

◐ The VAM-M1 to VAM-M4 and VAM-M6 tests pass; the rest are planned. Every test uses real Git repositories and local bare remotes
(`file://` and plain paths, with `insteadOf` where a test needs a canonical
form), a real fetcher round, and no network, as the fetcher's own tests do
([Repository-State-Fetcher.md § Key Integration Tests](Repository-State-Fetcher.md#key-integration-tests)).
The test clock is the only substitution in VAM-M1 to VAM-M3 (authored dates
are written with `GIT_AUTHOR_DATE`, so no fake Git is needed). The OTLP tests
receive with the in-process collector `ah-otel`'s own tests use
(`test_support.rs`), a real HTTP server, not a mock of the exporter. The
forge tests (VAM-M4) need a stand-in for the GitHub and GitLab APIs, a local
HTTP server replaying recorded responses; this is the one justified fake,
because the tests must run offline and must not depend on a live account.
As implemented (amended in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr): the
responses are not recorded from a live API. They are written by hand from
the public API documentation, which each fixture's header cites
(`crates/ah-vcs-activity/tests/fixtures/forge/`), so no test ever contacts a
forge.

| Test                                                                   | Milestone | What it checks                                                                                                                                                                                         |
| ---------------------------------------------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `vam_counts_commits_and_lines_per_author_repo_and_file_type`           | VAM-M1    | Two authors, two remotes, Rust, Markdown and a binary file; values equal the fixture's `git diff -U0`; binary files count no lines; a rename counts its content diff; a submodule bump counts nothing. |
| `vam_edited_lines_follow_zero_context_hunks`                           | VAM-M1    | A hunk replacing 3 lines with 5 is 3 edited and 2 added; `added + edited` equals `--numstat`.                                                                                                          |
| `vam_rebased_and_cherry_picked_changes_count_once`                     | VAM-M1    | A branch rebased onto another, a cherry-pick, and a fork carrying the same commits count each change once, under the upstream; an empty commit re-created within 14 days counts once.                  |
| `vam_amended_predecessor_is_not_counted`                               | VAM-M1    | After a force-push of an amended commit, only the new commit counts.                                                                                                                                   |
| `vam_windows_slide_with_the_clock`                                     | VAM-M1    | Moving the clock moves a commit out of `7d`, keeps it in `30d`; a future author date is skipped and reported.                                                                                          |
| `vam_generated_vendored_and_lock_files_are_classified`                 | VAM-M1    | `linguist-generated` at the commit, `vendor/`, `Cargo.lock`. Extended in VAM-M6: `.snap`, `.Designer.cs`; `linguist-documentation` after the three classes, unset or `false` marks nothing.            |
| `vam_runs_no_git_network_command_of_its_own`                           | VAM-M1    | With a Git wrapper recording argv, every network command is the fetcher's or a lazy blob read through `MirrorReader`.                                                                                  |
| `vam_reads_a_blobless_mirror_and_a_reprobuild_pool_without_writing_it` | VAM-M1    | A blob-less daemon mirror and a fixture pool: counts are right, the pool's configuration and refs are byte-identical after the pass.                                                                   |
| `vam_a_label_the_scrubber_would_change_drops_its_pair`                 | VAM-M2    | Added in VAM-M2: a pair whose author label the shield redacts is not exported, and its series are counted in `series_dropped`.                                                                         |
| `vam_exports_nothing_by_default_and_never_feeds_the_badge_ledger`      | VAM-M2    | Default configuration: no instrument recorded; with export on: badge tables unchanged.                                                                                                                 |
| `vam_otlp_series_match_the_local_report`                               | VAM-M2    | The in-process collector receives the series of `ah vcs-activity show --format json`, re-sent every `refresh-interval`, with `service.instance.id` set.                                                |
| `vam_series_bound_drops_the_least_active_pairs_and_counts_them`        | VAM-M2    | With `max-series` small, whole pairs are dropped in rank order and `series_dropped` equals the missing series.                                                                                         |
| `vam_recording_rules_dedupe_two_machines`                              | VAM-M2    | `promtool test rules` over two instances' expositions of one repository.                                                                                                                               |
| `vam_registry_merges_an_authors_features`                              | VAM-M3    | Three emails, an SSH-signed and an OpenPGP-signed commit and a GitHub no-reply address resolve to one configured author; a conflicting feature is counted; `.mailmap` applies.                         |
| `vam_cli_source_adds_links_and_unlinks_below_the_higher_sources`       | VAM-M3    | Added in VAM-M3: the CLI source's add (a derived key), link, move and unlink, and every request a higher source would override refused.                                                                |
| `vam_authors_cli_manages_the_registry_below_the_host_configuration`    | VAM-M3    | Added in VAM-M3: `ah vcs-activity authors add, link, unlink, list and conflicts` through the `ah` binary over a private home.                                                                          |
| `vam_authors_are_read_from_host_files_only`                            | VAM-M3    | Added in VAM-M3: no repository, workspace, database, environment or command-line layer adds an author or claims a feature.                                                                             |
| `vam_forge_import_adds_login_and_keys`                                 | VAM-M4    | Against the recorded-response server: an unknown email gains its account and keys; rate-limit headers stop the run.                                                                                    |
| `vam_forge_import_reads_gitlab_and_stops_at_its_rate_limit_headers`    | VAM-M4    | Added in VAM-M4: a GitLab public-email search, armored GPG keys and signing-capable SSH keys; `RateLimit-Remaining: 0` stops the run until `RateLimit-Reset`.                                          |
| `vam_same_value_through_every_surface`                                 | VAM-M5    | One value through OTLP, `ah daemon metrics` and the Prometheus listener.                                                                                                                               |

## Cross-references

- [Repository-State-Fetcher.md](Repository-State-Fetcher.md) § Consumers — this consumer.
- [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §1 item 4, §2 — the patch id, message digest and folding rules.
- [OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md) — the daemon's exporter and the shield.
- [Fleet-Observability.md](Fleet-Observability.md) §5, §5.1 — naming and the FOBS-M8 surface.
- [Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md) — the house style of a metrics spec.
- [Configuration.md](Configuration.md) § Key scopes — the `host` scope.
