---
title: Repository State Fetcher
status: Draft
last_updated: 2026-11-29
---

# Repository State Fetcher

<!-- cspell:words textconv autofetch unpushed refmap refspec refspec's injective symref taskpolicy partialclonefilter PRIO NOFOLLOW ELOOP -->

> **Status:** ◐ In progress. RSF-M1 (the fetcher crate, daemon-owned
> mirrors, rounds and the model store; the repository set, the scheduler
> with its server dependency task and the finalization nudge, interests,
> retained commits and the consumer API; the Reprobuild clone-cache mode;
> the configuration keys and `ah workspace repos`) is complete. RSF-M2 (the
> workspace feed as a consumer, the multi-tenant `NetworkOnly` mode with
> per-tenant credentials, the reader relations) is implemented; its
> amendments await the operator's review. RSF-M3 is planned. The
> design is approved
> 2026-11-19 by operator (relayed by fm-mgr), together with the pluggable
> mirror location (§ "Where it fetches") and the decisions on the badge merge
> target, session-less merge observations, the daemon's SSH agent and
> background fetching by default, each recorded where it applies. RSF-AREQ1
> and RSF-AREQ2 restate the operator's direction of 2026-11-19; RSF-AREQ3 to
> RSF-AREQ8 were confirmed 2026-11-24 by operator (relayed by fm-mgr), under
> the design approval of 2026-11-19.
>
> **Milestones:** [2026-11-19-Repository-State-Fetcher](../milestones/2026-11-19-Repository-State-Fetcher.milestones.org);
> the badge consumer is [Public-Telemetry-Badges M6](../milestones/2026-10-22-Public-Telemetry-Badges.milestones.org).

## Overview

The **repository state fetcher** is a component of the Agent Harbor daemon (and
of a server) that periodically fetches every repository of the workspaces it
knows, into bare mirrors rather than the user's checkouts, and publishes a
**model** of each remote: its branches and their tips, its default branch and
that branch's tip, and when each was last confirmed. Features that need to
know the state of repositories (badge merge detection, the workspace feed,
starting-point staleness, branch pickers) read the model and subscribe to its
change notifications; none of them fetch on their own.

It generalizes the fetch half of the workspace feed's commit producer
(`crates/ah-rest-server/src/workspace_feed.rs`), which already fetches the
tracked branches of enrolled workspaces into producer-owned bare caches, and
replaces it ([Workspace-Feed.md](Workspace-Feed.md#what-the-feed-carries)).

## Implementation Status

| Component                                                   | Status | Milestone                         |
| ----------------------------------------------------------- | ------ | --------------------------------- |
| Fetcher crate, daemon-owned mirrors, model store, scheduler | ✓      | RSF-M1 (stages 1, 2)              |
| Reprobuild clone-cache mirror location                      | ✓      | RSF-M1 (stage 3)                  |
| `[repository-fetcher]` configuration                        | ✓      | RSF-M1 (stage 4)                  |
| `ah workspace repos` remote state                           | ✓      | RSF-M1 (stage 4)                  |
| Workspace feed commit producer as a consumer                | ✓      | RSF-M2                            |
| Multi-tenant (`NetworkOnly`) mode on the fetcher            | ✓      | RSF-M2                            |
| Per-tenant repository credentials (multi-tenant)            | ✓      | RSF-M2                            |
| `MirrorReader` ahead/behind and containment helpers         | ✓      | RSF-M2                            |
| Plugin capability `repositories.read` (promotion monitor)   | ✓      | RSF-M3, RSF-M4; monitor PMON-M6   |
| Badge periodic merge detector as a consumer                 | ☐      | Badges M6                         |
| Platform SSH-agent socket discovery                         | ☐      | follow-up issue (§ "Credentials") |

## Authoritative Requirements

### RSF-AREQ1: Agent Harbor keeps an up-to-date model of the state of every repository of the workspace

Stated by the operator on 2026-11-19 (Zahary Karadjov, relayed by fm-mgr):
"We can do a periodic fetch to keep agent-harbor's understanding of the repos
in the workspace up-to-date. This is not only about merges, but also about tips,
available branches, etc." _Rationale:_ features that reason about repositories
(merge detection, staleness, branch lists, the workspace feed) need the
remote's current state, not the state the user's checkout last fetched.
_Observed by:_ a push, a new branch, a deleted branch and a default-branch
change on a remote are each visible in the model within one fetch interval,
with no command run by the user (`fetcher_models_push_new_branch_deletion_and_default_change`).

### RSF-AREQ2: One shared producer; every feature that models repository state consumes it

Stated by the operator on 2026-11-19 (relayed by fm-mgr): "Any feature that
needs to model the state of the repos one way or another becomes a consumer of
the data produced by this shared periodic fetcher." The fetcher is a
workspace-level component, not part of any one feature. _Rationale:_ one fetch
per remote per interval, one place for credentials, failure and offline
handling, instead of one poller per feature (three exist today). _Observed
by:_ badge merge detection and the workspace feed's commit producer read the
model and run no `git fetch` or `git ls-remote` of their own
(`feed_runs_no_git_network_command_of_its_own`, badges M6); two workspaces
that contain the same remote cause one fetch
(`one_mirror_per_remote_across_workspaces_and_url_forms`).

### RSF-AREQ3: The fetcher uses the git access the user already has, and never asks for more

On a user's machine it fetches with the user's own git configuration,
credential helpers and SSH agent, and never prompts: no terminal prompt, no
askpass dialog, no credential-manager window, no SSH host-key or passphrase
question. A repository it cannot read is reported with Git's reason and
retried later; it is never a reason to ask. On a multi-tenant server it lends
tenants no credential of the server's (as the workspace feed does today).
_Rationale:_ a background job that prompts interrupts the user at random and
can hang forever; one that borrows the server's credentials is a confused
deputy. _Observed by:_ a remote that requires a credential the environment
lacks yields `auth_required` with no process waiting on input
(`fetcher_never_prompts_and_reports_auth_required`).

### RSF-AREQ4: The fetcher never changes the user's checkouts

No ref, index, configuration, object store, hook or lock of a user's checkout
is written, and no maintenance (`gc`, `maintenance`) runs in it, because of the
fetcher. _Rationale:_ background writes into a checkout race with the user's
own git commands ("cannot lock ref"), move "ahead/behind" under them, and run
their repository's auto-gc at unexpected times. _Observed by:_ a checkout's
`.git` is byte-identical before and after fetch rounds that observed remote
changes (`fetcher_never_writes_the_users_checkout`).

### RSF-AREQ5: Repository state stays on the machine that fetched it

The model (URLs, branch names, tips) is local data of the daemon or server
that produced it. Only what a consumer's own spec already allows to leave
leaves: for badges, the blinded merge observation of a request already in the
user's ledger. _Rationale:_ branch names and private remotes are as sensitive
as the code. _Observed by:_ the fetcher makes no request other than Git's own
to the repositories' remotes (`periodic_detection_sends_only_blinded_fields`
for the one consumer that sends anything).

### RSF-AREQ6: One unreachable or slow repository never delays the others

Each repository fails, times out and backs off on its own; going offline
pauses fetching without losing the last known state, which stays readable and
is marked with when it was last confirmed. _Rationale:_ a workspace mixes
forges, VPN-only hosts and dead remotes. _Observed by:_
`one_failing_remote_does_not_delay_the_others`,
`offline_pauses_and_resumes_without_losing_state`.

## Non-goals

- **RSF-AREQ7:** the fetcher does not keep the user's
  checkouts up to date. Fetching into, pulling or fast-forwarding a checkout
  stays the user's (or their IDE's) action; consumers compare a checkout with
  the model read-only.
- **RSF-AREQ8:** the fetcher does not query forge APIs
  (pull-request lists, review state, CI). It models what Git itself can see.
  Forge state stays with the forge integrations (badges' webhooks,
  [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §2 item 3).
- The fetcher never creates, configures, prunes, repacks or garbage-collects a
  repository another tool owns, in particular a Reprobuild clone cache
  (§ "Where it fetches").

## Terms

- **Remote:** one repository on a server (or a local path) that some checkout
  names as a Git remote. Remotes are identified by their **canonical form**,
  computed with the badge identity's canonicalization
  ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §1 item 3,
  `canonicalize_remote`: `host/path`, lowercased, scheme, user info, port and
  `.git` dropped), moved to a neutral crate so the fetcher does not depend on
  the badges crate. A local-path remote has no canonical form and is
  identified by its canonical filesystem path. Which URL is canonicalized
  (amended in RSF-M1 stage 1, approved 2026-11-26 by operator, relayed by fm-mgr): the URL Git fetches
  (`git ls-remote --get-url`, `insteadOf` applied) when it is a network URL,
  so a shorthand an `insteadOf` expands (`gh:org/repo`) is identified by what
  it expands to; when that URL is local but the URL as the checkout writes it
  has a canonical form (a network URL a rewrite points at a local copy), the
  written URL's; otherwise the local repository's canonical path. A URL
  naming a remote helper (`<transport>::<address>`) is never fetched. A
  remote's **id** is the first 32 hex characters of
  `SHA-256("ah-rsf-remote-v1:" || "canonical" | "path" || ":" || identity)`,
  so it is a safe file name and a canonical form never collides with a path.
- **Mirror:** the bare repository a remote is fetched into: a daemon-owned
  mirror, or a Reprobuild clone cache (§ "Where it fetches").
- **Fetcher namespace (`N`):** the ref prefix the fetcher owns in a mirror. It
  writes, moves and deletes refs under `N` and nowhere else.
- **Checkout:** a user's working repository; never written by the fetcher.
- **Consumer:** a feature that reads the model.
- **Round:** one probe, and when needed one fetch, of one remote.

## Which repositories

`Serves: RSF-AREQ1, RSF-AREQ2`

The set is recomputed at the start of a scheduling pass from four sources,
then deduplicated by remote within an organization. As implemented (amended in
RSF-M1 stage 2, approved 2026-11-24 by operator, relayed by fm-mgr), a pass recomputes it when it is a
minute old or a withdrawn interest made it stale, not at every 10-second
pass, because planning enrolled workspaces runs their materializers and
reading every checkout runs Git; a remote a nudge or a new interest names
joins the set at once.

1. **Enrolled workspaces**: every repository of the closure the workspace feed
   plans today (`CatalogTrackedRepositories` in
   `crates/ah-rest-server/src/workspace_feed_sweep.rs`: every project of the
   catalog at the accepted revision through the workspace's own materializer).
   The fetcher fetches _all_ branches of these remotes, not only the `track`ed
   ones; `track` keeps meaning "what the feed reports"
   ([Workspace-Repositories.md](Workspace-Repositories.md#project-materializer-protocol)).
2. **Known checkouts** (daemon only): every Git checkout in
   `repository_catalog` (populated when `ah` or the TUI opens a repository) and
   every repository of the workspace root of a task (`tasks.workspace_path`),
   expanded to the workspace's member repositories by the detection rules of
   [Workspaces](Workspaces.md#auto-detection-algorithm). A checkout that no
   longer exists is dropped from the set (its mirror is kept until
   `mirror-retention`, below). As implemented (amended in RSF-M1 stage 2,
   approved 2026-11-24 by operator, relayed by fm-mgr): the members are the detected root's Git
   children (only those its `.ah-workspace` `repos` lists, when it lists
   them) and the root itself when it is a Git repository; the workspaces of
   sessions (`sessions.workspace_path`) count as task roots; a checkout's use
   is the latest of the catalog's `last_accessed`, its tasks' last update and
   its sessions' ends (now for a session still running), shared by every
   member of its workspace; and the checkout mappings of a path that no
   longer exists are forgotten.
3. **For each checkout, the remotes that matter**: the remote the badge
   identity picks (`origin`, else the first remote with a canonical form), and
   every remote a local branch names as `branch.<b>.remote` or
   `branch.<b>.pushRemote` (a fork that pull requests are pushed to). As
   implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by operator, relayed by fm-mgr), the
   identity remote is `origin` when the checkout has one, and also the remote
   the badge identity's own code picks when that is another (the first, in
   `origin`-first name order, whose URL has a canonical form): a local-path
   `origin` beside a forge `upstream` keeps both. A branch value that is not
   a configured remote (`.`, a URL) adds nothing. Other
   remotes a checkout happens to have (a teammate's fork added once) are not
   fetched. URLs are read from the checkout's own `remote.<name>.url`, with
   `url.<base>.insteadOf` applied as Git applies it, read-only
   (`git ls-remote --get-url`, `GIT_OPTIONAL_LOCKS=0`).
4. **Consumer interest**: a consumer may register a remote it needs kept
   current even when no checkout is active (badges registers the remote of
   every open request), with an expiry.

`repository-fetcher.exclude` removes remotes by canonical-form or path glob. A
remote named only by a repository's own committed configuration is never
added: only the user's checkouts, the catalog and consumers add remotes. As
implemented (amended in RSF-M1 stage 2, approved 2026-11-26 by operator, relayed by fm-mgr): a pattern
is matched against a remote's canonical form, a local-path remote's path,
and a checkout's path (an excluded checkout contributes no remote); a leading
`~/` is the daemon's home; `*`, `?` and `[…]` never match `/`, and `**` as a
whole component matches any number of components; an excluded remote is
never registered, so it has no model row.

**Activity tiers.** A remote is **active** when a session ran in one of its
checkouts, or a checkout of it was accessed (`repository_catalog.last_accessed`)
within `repository-fetcher.active-window`, or a consumer registered interest;
otherwise it is **dormant**. As implemented (amended in RSF-M1 stage 2,
approved 2026-11-24 by operator, relayed by fm-mgr), an enrolled workspace's repository is active too
(the workspace feed reports it at the active interval once it consumes the
fetcher, RSF-M2), and so are the remotes a session's end nudges. Active remotes are fetched every `interval`,
dormant ones every `dormant-interval`. This keeps a machine with hundreds of
old checkouts from fetching all of them every few minutes.

## Where it fetches

`Serves: RSF-AREQ2, RSF-AREQ4`

Three ways of obtaining the remote's objects were weighed:

| Option                                                        | For                                                                                                                                 | Against                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A. `git fetch` in the user's checkouts                        | No extra disk; objects already local; the user's `origin/*` stays fresh (what IDE autofetch does)                                   | Writes the user's refs, `FETCH_HEAD`, packs and `packed-refs` behind their back: concurrent user fetches fail with "cannot lock ref"; `git status` ahead/behind changes under them; `fetch.prune` deletes refs they may rely on; `gc --auto` runs in their repository; a reference-transaction hook runs; one remote shared by five sibling workspaces is fetched five times; checkouts inside session snapshots (AgentHarborFS) must not be touched at all. Violates RSF-AREQ4. |
| B. Mirror with persistent alternates into the user's checkout | Little extra disk                                                                                                                   | The mirror depends on objects the user's `gc` may prune or the user may delete: silent corruption (the hazard the workspace AGENTS.md warns about for the Reprobuild clones cache).                                                                                                                                                                                                                                                                                              |
| **C. A bare mirror per (organization, remote)** (chosen)      | Never touches checkouts; one fetch per remote however many checkouts or workspaces name it; the feed's existing cache model, proven | Extra disk and an initial download per remote, unless the mirror is a Reprobuild clone cache that already exists (below)                                                                                                                                                                                                                                                                                                                                                         |

**Choice: C, at a pluggable location** (approved 2026-11-19 by operator,
relayed by fm-mgr). `repository-fetcher.mirror-location` selects it:

- `daemon` (the default): **daemon-owned bare mirrors**, below.
- `reprobuild-clones`: the remote's existing **Reprobuild clone cache**, used
  under the rules of § "Reprobuild clone-cache mode", with a daemon-owned
  mirror for every remote that has no usable cache.

Both locations publish the same model; consumers read mirrors only through
`MirrorReader` and never learn which location a remote uses.

A consumer that must relate the remote to a checkout's own unpushed commits
(ahead/behind, a request head only in the checkout) runs its read-only query
in the mirror with the checkout's object directory as a **transient**
alternate (`GIT_ALTERNATE_OBJECT_DIRECTORIES` for that one process): nothing
is written to either repository's configuration, so there is no lasting
dependency (unlike option B).

### Daemon-owned mirrors (default)

- On a user's machine the mirror is a **blob-less partial clone**
  (`--filter=blob:none`; <https://git-scm.com/docs/partial-clone>): commits and
  trees only, which is what reachability needs. Blobs are fetched on demand,
  batched, when a consumer diffs (badge patch ids), through the same no-prompt
  environment. `repository-fetcher.filter = "none"` makes full mirrors. On a
  multi-tenant server mirrors stay full, as the feed's are today, because its
  fetches are address-pinned per process (`http.curloptResolve`), which a lazy
  promisor fetch would bypass.
- Mirrors are keyed by `(org_id, remote id)`, never per workspace (today the
  feed's key includes the workspace, `cache_path` in `workspace_feed.rs`). Two
  organizations never share a mirror.
- Layout: `<state dir>/repository-fetcher/<org>/<remote id>.git` (daemon: next
  to `daemon.sqlite`, directory mode `0700`; server: under the project
  materializer directory, where `workspace-feed/` is today, which it
  replaces). As implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by operator,
  relayed by fm-mgr): a server whose database is a SQLite file keeps them beside it as
  the daemon does, one whose database is PostgreSQL under its project
  materializer directory, and one with an in-memory database only under a
  project materializer directory configured for it, else it runs no fetcher;
  a multi-tenant server runs it in its `NetworkOnly` mode (§ "Credentials";
  amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._), with full mirrors
  whatever `filter` says.
  Anonymous Git homes go under `repository-fetcher/.scratch`, which no
  organization id can name. An organization id that is not a run of ASCII letters, digits,
  `-` and `_` is refused rather than escaped. Every write to a mirror holds an
  exclusive file lock on `<remote id>.git.rsf-lock` beside it (amended in
  RSF-M1 stage 1, approved 2026-11-24 by operator, relayed by fm-mgr).
- A round fetches the mirror's `origin` remote, whose URL it sets to the URL
  it tries, not `-- <url>` (amended in RSF-M1 stage 1, approved 2026-11-24 by operator,
  relayed by fm-mgr): fetching a URL with a filter makes Git record that URL as a second
  promisor remote in the mirror's configuration (measured on Git 2.54.0), and
  the blob-less filter is the mirror's own `remote.origin.partialclonefilter`.
  The configuration holds the URL without a password; a URL with one is passed
  in full to the round's probe and fetch processes only, as an `insteadOf` in
  their environment (`GIT_CONFIG_COUNT`), and their command lines name it
  without the password. The fetcher namespace is `N = refs/rsf`: branches are fetched to
  `refs/rsf/heads/*`; commits a consumer retains are pinned at
  `refs/rsf/keep/<consumer>/<commit>`.
- Mirrors run `gc.auto=0`, `maintenance.auto=false`; the fetcher runs
  `git maintenance run --task=gc` itself on a mirror at most daily, when no
  round is running on it. A mirror whose remote has not been in the set for
  `mirror-retention` (30 days) is deleted (it is a cache: deleting it costs a
  re-fetch), together with the remote's model rows. Both clocks are stamp
  files in the mirror (`rsf-maintained-at`, written at creation so the first
  maintenance is a day later, and `rsf-last-used-at`, written by every round;
  amended in RSF-M1 stage 1, approved 2026-11-24 by operator, relayed by fm-mgr). The maintenance runs
  with `-c repack.writeBitmaps=false` (amended in RSF-M1 stage 2, approved 2026-11-24 by
  operator, relayed by fm-mgr): in a blob-less mirror a commit kept from a checkout sits
  outside the promisor packs with promisor parents, so the reachability
  bitmap Git writes for a bare repository has no full closure and fails the
  whole repack (measured on Git 2.54.0); nobody clones from a mirror, so it
  needs no bitmap. In a blob-less mirror Git's repack keeps every object
  fetched from the promisor remote, reachable or not; only commits copied
  from a checkout leave when released.

### Reprobuild clone-cache mode

`Serves: RSF-AREQ2, RSF-AREQ4`

Reprobuild keeps one bare clone per upstream repository in a per-user
**pool**, `<root>/<host>/<owner>/<repo>.git`, which its workspace checkouts
borrow objects from. Its layout, configuration and integrity rules are
Reprobuild's, specified in `reprobuild-pm` (private):
`spec/Shared-Clone-Pool-Integrity.md` (pool layout §Overview, pool
configuration §3.1, borrower registry and retention hook §3.2–§3.3, pool lock
§3.4) and `spec/Workspace-And-Develop-Mode.md` §"Clone acceleration: shared
object cache" (cache-root resolution order, per-entry cross-process lock,
cache maintenance). The rules below follow the principle
`spec/Tool-Owned-Caches.md` § "Lifecycle" states for build-tool caches:
reclaiming a cache is its owner's explicit act, never a side effect of another
party's work. On a
machine where the user's repositories are already pooled, using the pool as
the mirror saves the initial download and the disk of a second copy.

The rules, each approved 2026-11-19 by operator (relayed by fm-mgr) where
marked **(operator)**:

1. **The fetcher never prunes or garbage-collects a pool (operator).** It runs
   no `gc`, `repack`, `prune`, `maintenance`, `commit-graph write` or
   `multi-pack-index` command in it, deletes no pack, never deletes the pool
   or its `<pool>.repro-lock`, and never writes the pool's configuration,
   `repro/` directory (borrower registry, retention hook, refill state) or
   hooks. Every git process it runs in a pool carries `-c gc.auto=0
-c maintenance.auto=false` and `--no-auto-gc --no-auto-maintenance` where
   the command takes them. As implemented (amended in the RSF-M1 stage 3
   review, approved 2026-11-24 by operator, relayed by fm-mgr), every process it runs under the pool's
   lock also carries `-c fetch.writeCommitGraph=false`: a fetch, and the
   lazy fetch a read starts, otherwise write a commit-graph into a pool
   whose own configuration does not set the key while the user's sets it to
   `true` (measured on git 2.54.0). Its daily mirror maintenance and
   `mirror-retention` apply only to daemon-owned mirrors.
2. **The fetcher fetches only refs it owns (operator).** In a pool its
   namespace is `N = refs/agent-harbor/rsf/<fetcher-id>`, where
   `<fetcher-id>` is a random 16-hex-character id the fetcher generates once
   and keeps in its state directory, so two Agent Harbor daemons of one user
   (another state directory, a test run) never touch each other's refs. As
   implemented (amended in RSF-M1 stage 3, approved 2026-11-24 by operator, relayed by fm-mgr), the
   namespace of one organization's remote is
   `refs/agent-harbor/rsf/<fetcher-id>/<org>`, because two organizations'
   remotes may resolve to one pool and two organizations never share fetcher
   refs, as they never share a daemon-owned mirror; the id is kept in
   `<fetcher dir>/.fetcher-id`, a name no organization id can take. It
   never creates, moves or deletes a ref outside `N`: not Reprobuild's
   `refs/heads/*`, not its `refs/cache/<workspace>/<branch>`, not `HEAD`. The
   round's fetch is
   `git -C <pool> fetch --refmap= --prune --no-tags --no-write-fetch-head
--no-auto-gc --no-auto-maintenance --no-recurse-submodules
origin +refs/heads/*:<N>/heads/*`. The empty
   `--refmap=` stops Git's opportunistic update of the refs the pool's own
   `remote.origin.fetch` maps (`+refs/heads/*:refs/heads/*`), and `--prune`
   with an explicit refspec prunes only refs that refspec's destination
   matches (<https://git-scm.com/docs/git-fetch#Documentation/git-fetch.txt---prune>),
   so it deletes only fetcher refs under `<N>/heads/`. The fetch passes no
   `--filter`: it then fetches what Reprobuild's own refresh of the same
   branches would (the pool's `remote.origin.partialclonefilter`, when it has
   one, else full objects). A `--filter` on a promisor remote with no filter
   configured records `remote.origin.partialclonefilter` in the pool's
   configuration, which makes every later refresh of the pool blob-less
   (measured on git 2.54.0, as `Shared-Clone-Pool-Integrity.md` §3.7 measured
   for a leaf). Retained commits are pinned at
   `<N>/keep/<consumer>/<commit>`. **A blob-less pool is fetched blob-less**
   (amendment 35; the direction approved 2026-11-24 by operator, relayed by
   fm-mgr; this wording approved 2026-11-29 by operator, relayed by fm-mgr): when the pool is
   blob-less, the fetch above carries
   `-c remote.origin.partialclonefilter=blob:none` before `fetch`, the
   filter a lazy read declares (rule 7), and still no `--filter`. Declared
   for the process, the filter is `origin`'s default filter for that fetch
   alone: Git requests `filter blob:none` and records nothing (measured on
   git 2.54.0; `--filter=blob:none` is not needed beside it, and alone it
   writes the key). Without it, the server answers a blob-less pool with a
   thin pack whose deltas may be based on blobs the pool lacks (an upstream
   change to an existing file), and with `GIT_NO_LAZY_FETCH=1` (rule 5) the
   fetch fails with "unresolved deltas left after unpacking". The fetch adds
   only objects and the fetcher's refs; nothing else in the pool changes, its
   configuration included. A full pool keeps the fetch above unchanged. A
   pool is **blob-less** when its configuration file sets
   `remote.origin.partialclonefilter`, or when `objects/pack` holds a
   `*.promisor` file (Git writes one beside every pack received from a
   promisor remote under a filter; it stays after the key is removed, and
   Reprobuild reads the same file for the same question). The check reads
   the pool's `config` with `git config --file … --get` and lists
   `objects/pack`, and writes nothing; a pool it cannot read is fetched as a
   full one. `extensions.partialClone` and `remote.origin.promisor` are no
   signal: Reprobuild gives every pool both (§3.1), full or not, and rule 3
   requires the first. Reprobuild creates every pool full; a pool turns
   blob-less when Git's first lazy fetch in it records
   `remote.origin.partialclonefilter=blob:none` (reprobuild-pm
   `issues/2026-11-12-refilled-pool-objects-go-into-promisor-packs-…`,
   finding B), which is how the blob-less pools observed on the fleet are
   configured.
3. **Only an existing, matching pool is used.** The fetcher never creates or
   clones a pool. For a remote with a canonical form, the candidate path is
   `<root>/<slug>`, where `<slug>` is Reprobuild's name for each of the
   remote's fetch URLs (host, then the URL's path segments, then `.git`). A
   candidate is used only when it is a bare repository whose
   `remote.origin.url` has the same canonical form as the remote (Reprobuild's
   slug is not injective, so the path alone does not identify the
   repository), whose `extensions.partialClone` names `origin`, and which the
   daemon's user owns. Otherwise, and for every local-path remote, the remote
   gets a daemon-owned mirror as in the default mode. The check runs at every
   round, so a pool that appears later is adopted, and the daemon-owned mirror
   it replaces then ages out under `mirror-retention`. As implemented
   (amended in RSF-M1 stage 3, approved 2026-11-26 by operator, relayed by fm-mgr): the candidates are
   the slugs of each URL the checkouts write (`remote.<name>.url` before
   `insteadOf`) and of each network URL Git fetches, then
   `<root>/<canonical form>.git`, because a checkout whose `insteadOf`
   points its forge URL at a local copy fetches a local path whose slug is
   not the pool's; the candidate entry itself must be a directory (a
   symbolic link there is not followed), its Git directory must be the
   candidate itself (`rev-parse --absolute-git-dir` with the search stopped
   at its parent), and ownership is compared with the effective user on
   Unix only (on Windows Git's own `safe.directory` check applies); the
   location a round used is recorded in the remote's `mirror_kind`; and
   commits the remote keeps are pinned again in the mirror a round used when
   they have no pin there, copied from the remote's other mirror (the
   daemon-owned mirror a pool replaced, or the pool a daemon-owned mirror
   replaced) when the used mirror lacks them, so an adopted pool keeps what
   consumers retain.
4. **Root.** `repository-fetcher.reprobuild-clones-root` names the
   `…/reprobuild/clones` directory. Unset, the fetcher resolves it in
   Reprobuild's order from the daemon's own environment:
   `REPRO_WORKSPACE_CLONES` (used verbatim), then
   `$XDG_CACHE_HOME/reprobuild/clones`, then `%LOCALAPPDATA%\reprobuild\clones`
   on Windows, then `~/.cache/reprobuild/clones`. Reprobuild's per-drive rule
   for a Windows workspace on another drive depends on a workspace and is not
   applied; such a user sets the key.
5. **The pool's lock.** Every write the fetcher makes in a pool (a round's
   fetch, a `keep`, a lazy blob fetch, deleting its own refs) holds
   Reprobuild's per-entry cross-process lock for that pool, the one Reprobuild
   holds while it creates, refreshes or maintains it and while its refill
   transport writes. The fetcher waits for the lock at most `probe-timeout`;
   if it cannot take it the round is **deferred** to the next pass, which is
   not a failure and grows no backoff. Probes (`ls-remote`) and reads take no
   lock: Git readers are safe against a concurrent writer. As implemented
   (amended in RSF-M1 stage 3, approved 2026-11-26 by operator, relayed by fm-mgr): the lock is the
   sibling file `<pool>.repro-lock`, taken as Reprobuild takes it, an
   exclusive `flock(2)` on a close-on-exec descriptor opened
   `O_CREAT | O_RDWR` mode `0600` on Unix and an open with no sharing
   (`dwShareMode = 0`) on Windows, where a byte-range lock would not exclude
   Reprobuild; on Unix the open also carries `O_NOFOLLOW` (amendment 36,
   approved 2026-11-29 by operator, relayed by fm-mgr): Reprobuild creates the file as a regular file,
   so a symbolic link at `<pool>.repro-lock` is not its lock; the open then
   fails (`ELOOP`), and so does the round, keep or retention that needed the
   lock, with nothing written in the pool and nothing created at the link's
   target; a round takes it only after its probe found tips that differ
   from `<N>/heads/*`, so an unchanged remote costs Reprobuild nothing; and
   every process the fetcher runs while it holds the lock is limited to 60
   seconds (or its own shorter limit) and ended at that limit with `SIGTERM`
   and a 3-second grace before `SIGKILL`. These are the bounds Reprobuild
   gives its own best-effort holder, the cache-ref push
   (`Shared-Clone-Pool-Integrity.md` §3.4), so a Reprobuild operation queued
   behind a round, whose waiters give up after two minutes, outlasts it, and
   Git removes its lock files (`packed-refs.lock`) on `SIGTERM` instead of
   leaving them for Reprobuild's next refresh. A round's fetch and a keep's
   copy run with `GIT_NO_LAZY_FETCH=1`: a lazy fetch would record a filter
   (rule 7), and a checkout that borrows from the pool would wait for the
   lock the keep holds. A round's fetch therefore needs no lazy fetch in a
   blob-less pool: it is blob-less there (rule 2, amendment 35, approved
   2026-11-29 by operator, relayed by fm-mgr). A keep's copy from a checkout is not a fetch of the
   promisor remote and cannot be filtered without leaving the commit's own
   blobs behind; it needs no lazy fetch either, because it asks for a pack
   that is not thin, and what the checkout cannot supply is fetched from
   `origin` blob-less, the filter declared as here (§ "Reading and
   subscribing", the keep copy, amendment 37, amended in RSF-M1, _Approved 2026-12-01 by ZK (amendment 37, the keep copy)._). The source's `upload-pack` sets
   `GIT_NO_LAZY_FETCH` to 1 itself unless it is explicitly 0
   (<https://git-scm.com/docs/git-upload-pack#_environment>); the fetcher
   never sets it to 0.
6. **Probe and fetch go to the pool's `origin`.** In a pool the probe is
   `git -C <pool> ls-remote --symref origin HEAD 'refs/heads/*'` and the fetch
   uses `origin`, the pool's promisor remote, so the pool's own settings for
   it apply, with the same no-prompt environment as every round. The URL the checkouts
   name is not tried in a pool; a failure is reported against the pool's URL
   (user info removed).
7. **Reads that need missing objects.** `MirrorReader` reads a pool with
   `GIT_NO_LAZY_FETCH=1`. A read that needs blobs the pool lacks (a badge
   patch id) takes the pool's lock (rule 5) and lets Git fetch them from the
   pool's promisor `origin`, with `-c remote.origin.partialclonefilter=blob:none`
   on that process's command line. Git's lazy fetch otherwise records that
   filter in the pool's configuration when none is set (measured on git
   2.54.0; Reprobuild's §3.1 pool configuration sets none); declared for the
   invocation, it leaves Git nothing to record, so the read adds objects and
   changes no ref and no configuration. A round's fetch of a blob-less pool
   declares the same option (rule 2, amendment 35), and so does a keep's
   fetch from the upstream of what a checkout could not supply (amendment
   37, amended in RSF-M1, _Approved 2026-12-01 by ZK (amendment 37, the keep copy)._). A lazy fetch asks for the
   missing objects by id and sends no "have" lines, so its pack has no delta
   against an object the pool lacks. These are objects Reprobuild's own
   refill would add for a reader of the same commits. Such a read is bounded
   as every process under the lock is (rule 5; amended in RSF-M1 stage 3,
   approved 2026-11-24 by operator, relayed by fm-mgr).
8. **Leaving a pool.** When a remote leaves the set, or the fetcher stops
   using the pool, the fetcher deletes its own refs under `N`
   (`git update-ref -d`, under the lock) after `mirror-retention`. The objects
   they held become unreachable in the pool and leave it on Reprobuild's
   maintenance, on its terms. As implemented (amended in RSF-M1 stage 3,
   approved 2026-11-24 by operator, relayed by fm-mgr): the fetcher records each pool a remote uses, and
   when, in its own state directory (`<fetcher dir>/.reprobuild-pools/<org>/<remote id>`,
   a name no organization id can take), since nothing may be written in the
   pool; the deletion is one `update-ref --stdin` transaction under the lock
   taken without waiting (a pool Reprobuild holds is tried at the next
   hourly check); a remote's model rows are deleted once neither a pool
   record nor a daemon-owned mirror of it is left.
9. **Where it applies.** Only on a single-tenant daemon or server, running as
   the user who owns the pools. A multi-tenant server refuses to start with
   `mirror-location = "reprobuild-clones"`.

The pool's objects then serve two readers: Reprobuild's borrowing checkouts,
and the fetcher's model. The fetcher's refs keep their objects reachable, so
Reprobuild's maintenance keeps them while the fetcher holds them; that is the
disk the fetcher costs in this mode.

## Credentials

`Serves: RSF-AREQ3`

**On a user's machine (single-tenant: the daemon, or a single-user server)**
git runs in the daemon's own environment, exactly as the feed's `AnyUrl` mode
does today: the user's global and system configuration, credential helpers,
`~/.netrc`, SSH identities and agent. In addition, the transport settings a
user may have put in the _checkout's_ own `.git/config` for that remote are
carried into a daemon-owned mirror's configuration when the mirror is created
and whenever the checkout's value changes: `core.sshCommand`, `http.*` /
`http.<url>.*`, `credential.*` / `credential.<url>.*`, and `url.*.insteadOf`.
These are the user's own settings (Git refuses a checkout the user does not
own, `safe.directory`), and without them a checkout that fetches with a
per-repository SSH key could not be fetched by the mirror. No other key is
copied, and nothing is copied into a Reprobuild pool (rule 1 above). How
(amended in RSF-M1 stage 1, approved 2026-11-26 by operator, relayed by fm-mgr): the keys are read with
`git config --local --includes --list -z` from every checkout naming the
remote, in checkout path order, and written whole into the file
`rsf-transport.config` that the mirror's configuration includes
(`include.path`), so a key a checkout drops leaves the mirror too; a
value-less boolean is written as `true`.

Never prompting, for every git process the fetcher starts:

- stdin is `/dev/null` and the process has no controlling terminal (new
  session, `setsid`; on Windows `CREATE_NO_WINDOW` / `DETACHED_PROCESS`);
- `GIT_TERMINAL_PROMPT=0`; `GIT_ASKPASS`, `SSH_ASKPASS` and `DISPLAY` /
  `WAYLAND_DISPLAY` removed, `SSH_ASKPASS_REQUIRE=never`;
- `GCM_INTERACTIVE=never` (Git Credential Manager would otherwise open a
  browser or dialog);
- SSH runs with `-o BatchMode=yes` (no passphrase, no host-key confirmation):
  `GIT_SSH_COMMAND` is set to the effective `core.sshCommand` of the mirror
  (or `ssh`) followed by `-o BatchMode=yes`; an unknown host key therefore
  fails as `auth_required`/`unreachable`, it is never accepted;
- the redirecting variables the feed strips today (`GIT_DIR`, `GIT_WORK_TREE`,
  `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`,
  `GIT_COMMON_DIR`, `GIT_NAMESPACE`, `GIT_CONFIG_PARAMETERS`, …) are removed;
- also (amended in RSF-M1 stage 1, approved 2026-11-26 by operator, relayed by fm-mgr): `-c
core.askPass=` on every command, because a configuration file can name an
  askpass program too; `GIT_CONFIG_COUNT` and `GIT_SSH` removed (the former
  is environment-injected configuration like `GIT_CONFIG_PARAMETERS`; the
  latter is superseded by the `GIT_SSH_COMMAND` the fetcher sets);
  `GIT_OPTIONAL_LOCKS=0`, so reading a checkout takes no optional lock; and
  every process killed with its process group at its limit (`probe-timeout`
  for the probe and local commands, `fetch-timeout` for the fetch). The
  effective SSH command is the daemon environment's `GIT_SSH_COMMAND`, else
  the mirror's `core.sshCommand`, else `GIT_SSH` (quoted), else `ssh` —
  Git's own order;
- argv only, `--` before every URL, URLs beginning with `-` refused.

A failure Git reports as authentication (`could not read Username`,
`Authentication failed`, `Permission denied (publickey)`, HTTP 401/403) puts
the remote in state `auth_required`, with Git's reason, and goes to the
maximum backoff at once: retrying a missing credential every minute is noise.
It is shown once (`ah workspace repos`, the TUI repository list), never as a
prompt.

**The daemon's SSH agent** (approved 2026-11-19 by operator, relayed by
fm-mgr: option (a)). The daemon fetches with the environment it was started
with; an auto-daemonized daemon inherits the environment of the `ah`
invocation that started it ([Auto-Daemonization.md](Auto-Daemonization.md#spawning-model)).
When that environment has no usable SSH agent (`SSH_AUTH_SOCK` unset, or its
socket no longer accepts connections), an SSH remote that needs the agent
fails as `auth_required`, and its reason says that the daemon has no SSH
agent and was started without one, or that the agent it was started with is
gone, so the remote stays `auth_required` until the daemon is restarted from
an environment with an agent. No `ah` client hands the daemon its own
`SSH_AUTH_SOCK`. Discovering the platform's agent socket from its well-known
location (launchd's on macOS, `$XDG_RUNTIME_DIR/ssh-agent.socket` or `gcr` on
Linux) is a filed follow-up
([issue](../issues/2026-11-19-the-daemon-does-not-discover-the-platforms-ssh-agent-so-ssh-remotes-stay-auth-required-when-it-was-started-without-one.org)).

**On a multi-tenant server** the feed's `NetworkOnly` policy (anonymous
environment, https/http/git only, host vetting and address pinning,
`workspace-feed.fetch-allow`;
[Workspace-Feed.md](Workspace-Feed.md#what-the-feed-carries)) is the fetcher's
multi-tenant mode. As implemented (amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): **every** Git process of a multi-tenant fetcher is
anonymous, not only its probes and fetches: its local reads and writes of a
mirror (a mirror's creation, reading tips back, `keep`, a consumer's
`MirrorReader`) start from the same empty environment with an isolated home,
which each operation makes fresh and removes when its last process is done,
so no configuration file of the server account is read anywhere; a URL that
is not an anonymous network URL (a local path, `file://`, SSH, a remote
helper) is refused when it is registered, so it gets no model row, and again
by every round; a multi-tenant reader never fetches lazily; its set is the
enrolled workspaces' closures alone (the known checkouts of item 2 are the
daemon's, and a path a tenant's task or session names is never read); and
session finalization does not nudge it, since a hosted session's workspace
path is an executor's, not the server's.

**Per-tenant credentials** (decided 2026-11-26 by operator, relayed via
promotions/main-manager/fm-mgr; planned wording of 2026-11-26 _Approved 2026-12-01 by ZK (the 2026-11-26 RSF-M2/M3 wording)._; implemented in RSF-M2, this description amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._). A multi-tenant server fetches a tenant's private
repositories with that tenant's own credential, so private repositories work
in `NetworkOnly` mode. It reuses the scoped repository credentials the server
already keeps, not a second store
([Workspace-Repositories.md](Workspace-Repositories.md), "Scoped repository
credentials"). A tenant's repository names a credential reference: the
`credential` its workspace membership gives the repository, which the
server's set source reads from the plan of the enrolled workspace's closure.
The secret is read from the server's repository credential store
(`<project-materializer-dir>/credentials/<org-id>/<reference>.json`,
`DirectoryCredentialSource`, with its checks: a plain reference, a private
file the server's user owns, no symbolic link) only for that organization's
remote. It is served to the round's Git by the credential broker a confined
materializer fetch uses, scoped to the round's vetted fetch URLs: the round
passes `-c credential.helper=cache --socket <broker socket>` and
`-c credential.useHttpPath=true` to its probe and fetch after the anonymous
runner's reset of `credential.helper`, and the broker answers Git's stock
`credential-cache` client for those URLs only, so the secret crosses the
broker's socket alone. The fetcher accepts only `credential.*` settings from
the store's side. A remote that several of one organization's workspaces name
with different references is fetched with the first, in name order, that the
store holds. Every other `NetworkOnly` rule stays: the anonymous environment,
the transport allow-list, host vetting and address pinning (a refused host is
refused before the store is read), no redirect, and
`workspace-feed.fetch-allow`. The secret is never in argv, the environment,
the mirror's configuration, the store or a log. A remote with no reference,
or a reference the store does not serve, is fetched anonymously as before. If
a round fails, its reason names the reference, never the secret: "fetched
with credential reference `<ref>`", or the store's reason for each reference
it could not serve followed by "fetched anonymously"; a refusal by the
remote is `auth_required`. One organization's mirror is never fetched with
another's credential: mirrors are per organization, and the reference is
looked up in the remote's own organization's directory. The broker serves
HTTP(S) Basic credentials only; SSH remotes stay refused. Any reference the
store holds in the tenant's own organization may serve that tenant's
remotes; no release through admission, the step that releases a credential
to an agent session, is required, because the fetcher only reads branch
tips and never hands a credential to an agent. _Approved 2026-12-01 by ZK
(which credentials a tenant's private repository may use)._

## A round

`Serves: RSF-AREQ1`

1. **Probe**: `git ls-remote --symref -- <url> HEAD 'refs/heads/*'` (one round
   trip, protocol v2; in a pool, against `origin`, rule 6). It yields every
   branch tip and the remote's default branch (`ref: refs/heads/<b>\tHEAD`). If
   every tip and the default branch equal the model's and every tip's commit
   is in the mirror, the round ends here: the model's `confirmed_at` is updated
   and no notification is sent. As implemented (amended in RSF-M1 stage 1,
   approved 2026-11-24 by operator, relayed by fm-mgr), the fetch is skipped exactly when the probe's tips
   equal the mirror's `<N>/heads/*` (which implies every tip is in the mirror);
   the model is then compared with what the mirror holds, so a round after a
   crash between a fetch and its commit records the change without fetching
   again.
2. **Fetch** (only when the probe differs, or on the first round):
   `git fetch --prune --no-tags --no-write-fetch-head --no-auto-gc
--no-recurse-submodules [--filter=blob:none] -- <url>
+refs/heads/*:<N>/heads/*` (in a pool, the form of rule 2; in a daemon-owned
   mirror, `origin` in place of `--filter=blob:none -- <url>`, with
   `--refmap=`, § "Daemon-owned mirrors"). For a
   daemon-owned mirror the URL is tried in the order: the URL that last
   succeeded, then each other URL checkouts give for the same remote (an `ssh`
   and an `https` form of one repository share a mirror and the one that
   authenticates wins).
3. **Read back** the tips from the mirror's `<N>/heads/*` (what was fetched,
   not what the probe advertised — the feed's rule), and the default branch
   from the probe. A remote that advertises no `HEAD` symref (an empty
   repository, a dumb HTTP server) has no default branch in the model; it is
   not guessed.
4. **Commit** the model change in one transaction (below) and then notify.

Tags are not fetched or modelled in this version; a consumer that needs them
is a reason to add `refs/tags/*` to the probe and refspec.

## Scheduling, limits, failure and offline

`Serves: RSF-AREQ6`

- One scheduler task per daemon or server (registered with the server's
  dependency tasks, as the feed sweep is), waking every 10 s to start the
  rounds that are due. Each remote has its own `next_due_at`: `interval`
  (active) or `dormant-interval` (dormant), with ±10 % jitter so remotes do not
  synchronize.
- **Concurrency**: at most `max-concurrent` rounds at once (default 4) and at
  most `max-per-host` per host (default 2), so a workspace of thirty GitHub
  repositories does not open thirty SSH connections at once.
- **Timeouts**: the probe is killed (with its process group) after
  `probe-timeout` (60 s), a fetch after `fetch-timeout` (10 min). A timed-out
  round is a failure.
- **Backoff**: a failed round reschedules the remote after
  `min(interval × 2^(failures-1), max-backoff)` (max 1 h), the shape
  `crates/ah-starting-point/src/branch_maintenance.rs` already uses;
  `auth_required` and `not_found` go to `max-backoff` directly. Success resets
  the count. A round deferred on a pool's lock is not a failure. As
  implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by operator, relayed by fm-mgr),
  `interval` here is the interval of the remote's tier (`dormant-interval`
  for a dormant remote), and the ±10 % jitter applies to the due time after a
  success only, so a backoff is exact.
- **Offline**: when every round in a pass fails with a name-resolution or
  connection error, the fetcher marks the machine **offline**, stops starting
  network rounds, and probes one remote per `interval` until one succeeds; then
  every remote whose last success is older than its interval is due at once.
  Offline failures do not count towards a remote's backoff. Local-path remotes
  keep being fetched. As implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by
  operator, relayed by fm-mgr), "a pass" is the rounds since the last network round that
  reached a remote, because rounds run on tasks of their own and one remote
  due alone in a 10-second pass would otherwise make a single dead VPN host
  look like an offline machine: a network round that cannot connect
  (`unreachable`) waits, unrecorded and not restarted, for a verdict; when
  the waiting failures span two hosts, or every network host of the set, the
  machine is offline and they are recorded as state `offline` with Git's
  reason, the failure count, model, `confirmed_at` and `next_due_at` kept;
  when a network round reaches a remote (success, `auth_required`,
  `not_found`) they are recorded as ordinary failures and an offline machine
  is online again; a failure that waited an active interval is recorded as an
  ordinary failure. Offline probes take the network remotes in turn, one per
  active interval. A network remote is one with any URL that is not a local
  path.
- **Nudges**: a consumer or command may ask for a round now
  (`request_refresh(remote)`), coalesced with a round already queued or running
  and limited to one per remote per 30 s. Session finalization nudges the
  remotes of the session's repositories, so the model catches the push the
  session just made. As implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by
  operator, relayed by fm-mgr): a nudge makes the remote due at once whatever its
  backoff and wakes the scheduler (an offline machine still starts no
  network round but its probe); "the session's repositories" are the members
  of the workspace its workspace path belongs to, with their remotes that
  matter, registered first when not yet known; and the nudge is made where
  the server's session store records a session's terminal status (the same
  point that runs the badge finalization check), so a session whose end the
  foreground `ah` process writes to the database itself is not nudged and is
  caught by its remotes' next scheduled round.
- **Daemon lifetime**: rounds do not count as daemon activity
  ([Auto-Daemonization.md § Activity and idle shutdown](Auto-Daemonization.md#activity-and-idle-shutdown));
  a stopped daemon fetches nothing, and on start every overdue remote is due.
- **Priority**: rounds run at reduced CPU and I/O priority where the platform
  has one (`nice` and the idle I/O class on Linux, `taskpolicy -b` on macOS,
  `BELOW_NORMAL_PRIORITY_CLASS` on Windows). Every Git process of a round is
  started that way (niceness raised by 10; on macOS the background band
  `PRIO_DARWIN_BG` that `taskpolicy -b` sets); a platform that refuses runs it
  at its usual priority.
- **Concurrency with a mirror's own reads**: a round takes a per-mirror lock
  of the fetcher's (and, in a pool, Reprobuild's lock, rule 5); consumer reads
  do not.

## Configuration

`Serves: RSF-AREQ1, RSF-AREQ6`

A new `[repository-fetcher]` section
([Configuration.md](Configuration.md#repository-fetcher-section)). Repository
and workspace scopes may not set it: a cloned repository must not be able to
switch the fetcher off for the user, widen what it fetches, or point it at
other URLs or another mirror location.

**Defaults** (approved 2026-11-19 by operator, relayed by fm-mgr): background
fetching is **on by default**, every **5 minutes** for active remotes and
**hourly** for dormant ones. On the daemon this fetches the user's private
repositories in the background with their own credentials; each round is an
authenticated access the forge logs (§ "Privacy"). The server keeps the feed's
current one minute. The workspace feed's commit producer, which since RSF-M2
consumes the fetcher, records at the same interval (amended in RSF-M2,
_Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._).

As implemented (amended in RSF-M1 stage 4, approved 2026-11-24 and 2026-11-26 by operator, relayed by fm-mgr):

- **Defaults by process.** A key the section does not set keeps the built-in
  default of the process that reads it: the daemon's (`FetcherConfig::daemon`:
  5 minutes, blob-less mirrors) on a device daemon (`ah daemon serve` and the
  auto-daemonization target, the processes that run the account limits
  scheduler), a server's (`FetcherConfig::server`: one minute, full mirrors)
  on `ah-rest-server` and `ah server start`.
- **Where the daemon reads it.** Every key is `host` scope
  ([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)),
  process input not admitted: the loader takes the section only from the
  system file, the account's managed file and the user's own file, and
  refuses a value any other layer set (a repository's `.agents/config.toml`,
  a workspace file even at its enrolled revision, a database layer, the
  environment, `--config`, the command line), warning once with the key and
  the layer. The daemon is a machine-wide background job whose configuration
  would otherwise depend on the directory it happened to be started from.
  `ah config --explain-security` reports each key's scope, every refused
  value, and the value the daemon uses as the effective one. Every key is
  also a `TrustedScopesOnly` security-critical key. `exclude` is
  `host-narrowable` (a workspace or repository may add exclusions for its own
  tasks once per-task narrowing is resolved, and is refused until then), and
  `enabled` and `exclude` are `org-scoped`. (approval: pending: this bullet
  states the scope in place of amendment 27's filter.)
- **Ranges.** Durations are strings in the configuration duration syntax
  (`45s`, `30m`, `2h`, `7d`, a bare number of seconds) and must be positive (a
  zero interval would fetch at every pass, a zero timeout kill every round, a
  zero retention delete a mirror as soon as its remote left the set);
  `max-concurrent` and `max-per-host` are at least 1; every `exclude` entry is
  a non-empty glob that compiles; `reprobuild-clones-root` is an absolute
  path, so its meaning does not depend on the daemon's working directory.
- **A refused value.** The REST server refuses to start, naming the key. The
  daemon, which serves much more than the fetcher, keeps running with the
  fetcher off and logs the key: running the fetcher on defaults the user
  overrode could fetch what they excluded. `ah workspace repos` then shows the
  model as not being refreshed. As amended in the RSF-M1 stage 4 review
  (approved 2026-11-24 by operator, relayed by fm-mgr): a system, managed or user file that does not
  load at all (a TOML or schema error anywhere in it, or an unreadable file)
  is refused the same way, since the loader drops the whole file, its
  `exclude` with it; and the daemon reads the host configuration (no
  workspace or repository detected from its working directory), so a pin in
  a workspace or database layer cannot mask the user's own value.
- **Rule 9's refusal** (§ "Reprobuild clone-cache mode") is checked when a
  server's TOML file is loaded and again at boot, so it also covers a
  configuration that reached the server otherwise (`ah server start`).

## The published model

`Serves: RSF-AREQ1, RSF-AREQ2`

### Store

Tables in the daemon or server database (`ah-local-db`, SQLite and PostgreSQL;
on hosted PostgreSQL classed like the feed tables, written by the background
login):

- `repository_remotes` — one row per `(org_id, remote_id)`: `canonical_remote`
  (nullable for a local path), `display_url` (user info removed; never a
  secret), `fetch_urls` (JSON array, user info removed), `mirror_kind`
  (`daemon` | `reprobuild_pool`), `default_branch` (nullable), `default_tip`
  (nullable), `generation` (increments on every change of any tip or of the
  default branch), `state` (`pending` | `ok` | `auth_required` | `not_found` |
  `unreachable` | `timed_out` | `offline` | `error`), `last_error`,
  `last_attempt_at`, `confirmed_at` (the last successful round: "this state
  was true at"), `changed_at`, `consecutive_failures`, `next_due_at`, `tier`,
  and (amended in RSF-M1 stage 1, approved 2026-11-24 by operator, relayed by fm-mgr) `last_fetch_url`
  (the URL that last succeeded, user info removed: what step 2 of a round
  tries first) and `created_at`. `repository_checkout_remotes` is keyed by
  `(org_id, checkout_path, remote_name)`. On hosted PostgreSQL the three
  tables of stage 1 take the workspace feed sweep tables' posture with
  `SELECT, INSERT, UPDATE, DELETE` for the background login
  (`REPOSITORY_FETCHER_PRIVILEGES` in `ah-migrate`).
- `repository_remote_branches` — `(org_id, remote_id, branch)` → `tip`,
  `first_seen_at`, `changed_at`. A deleted branch's row is removed.
- `repository_checkout_remotes` — which checkout (path, workspace root,
  workspace id when enrolled, remote name) maps to which remote, with
  `last_seen_at`.
- `repository_fetcher_interests` and `repository_fetcher_keeps` — consumer
  interest (remote, consumer, key, expires_at) and retained commits (remote,
  consumer, commit, key). As implemented (amended in RSF-M1 stage 2, approved 2026-11-24 by
  operator, relayed by fm-mgr; migration `20261121000100_repository_fetcher_interests_keeps`):
  `repository_fetcher_interests` is keyed by `(org_id, remote_id, consumer,
interest_key)` with `expires_at`, `created_at` and `updated_at`;
  `repository_fetcher_keeps` by `(org_id, remote_id, consumer, keep_key,
commit_id)` with `created_at`; both cascade with their remote, and on
  hosted PostgreSQL take the model tables' posture (`SELECT, INSERT, UPDATE,
DELETE` for the background login).

A round's changes to one remote (its branches, default branch, generation,
state) commit in one transaction, so a reader never sees half a round.

### Reading and subscribing

A crate `ah-repository-fetcher` exposes, in-process:

- `RepositoryState::remotes()`, `remote(id)`, `branches(id)`,
  `remote_for_checkout(path, remote_name)`, `by_canonical(canonical)`:
  snapshots read from the store.
- `subscribe() -> broadcast::Receiver<RemoteChanged>`, where `RemoteChanged {
remote_id, generation, default_branch: Change<Option<String>>, branches:
Vec<BranchChange { branch, old, new }> }` is sent after the transaction
  commits. A state change without a tip change (`ok` → `offline`) is sent as
  `RemoteStatusChanged`. As implemented (amended in RSF-M1 stage 1, approved 2026-11-24 by
  operator, relayed by fm-mgr), both travel on one channel,
  `broadcast::Receiver<RepositoryEvent>` with variants `RemoteChanged` and
  `RemoteStatusChanged { old, new, error }`, and `RemoteChanged` also carries
  `default_tip: Change<Option<String>>`, since the default branch's tip can
  move while the default branch stays.
- `mirror(id) -> MirrorReader`: read-only Git in the mirror (`rev-list`,
  `merge-base`, `diff`, `patch-id`, …), with the same no-prompt environment
  (a lazily fetched blob may need the network; in a pool, rule 7) and
  optionally a checkout as a transient alternate. As implemented (amended in
  RSF-M1 stage 2, approved 2026-11-24 by operator, relayed by fm-mgr): the reads are one organization's
  `RepositoryState` (`fetcher.state(org)`), whose `subscribe` is the one
  channel of every organization's events, filtered by `org_id`;
  `MirrorReader` runs only a fixed list of reading commands (`cat-file`,
  `diff`, `diff-tree`, `log`, `merge-base`, `rev-list`, `rev-parse`, `show`,
  …), refusing the options that would make one of them write a file or read
  outside the mirror (`--output`, `--no-index`, in full or abbreviated; added
  by the stage 2 review, approved 2026-11-24 by operator, relayed by fm-mgr), with
  `GIT_NO_LAZY_FETCH=1` unless the consumer asks it to fetch missing
  objects, in which case each command holds the mirror's write lock; the
  checkout's object directory (`rev-parse --git-common-dir`) is passed as
  `GIT_ALTERNATE_OBJECT_DIRECTORIES` to each process and written nowhere.
  Also (amended in RSF-M1 stage 3, approved 2026-11-24 by operator, relayed by fm-mgr): `patch-id`
  reads a diff on its stdin, so a reader does not run it alone;
  `MirrorReader::patch_ids(diff command)` runs one of `diff`, `diff-tree`,
  `log` and `show` under the same checks, with `--no-ext-diff
--no-textconv --no-color`, and pipes its output into
  `git patch-id --stable`, answering `(patch id, commit)` pairs. As
  amended in the RSF-M1 stage 3 review (approved 2026-11-24 by operator, relayed by fm-mgr): it
  refuses `--ext-diff` and `--textconv` (in full or abbreviated; `--text`
  stays allowed), since either would undo the two options it passes first
  and let the diff run a program the configuration or attributes name;
  and it ends a diff that prints more than 64 MiB, failing the call, so the
  diff, and the `patch-id` input and output derived from it, are bounded
  in memory.
  As amended in VAM-M1 (approved 2026-11-29 by operator, relayed by fm-mgr): `check-attr` joins
  the reading commands (with `--source=<commit>`, Git 2.40 or later, it reads
  a commit's own `.gitattributes`; VCS activity metrics read
  `linguist-generated` and `linguist-vendored` with it); the bounded diff
  read is public as `MirrorReader::diff(diff command)`, the same checks,
  options and 64 MiB bound without the `patch-id` step, for a consumer that
  parses the patch itself; and a read ended at the bound fails with
  `GitFailureKind::OutputTooLarge` rather than `Exited`, so a consumer can
  tell a commit too large to read from a read that failed.
- `request_refresh(id)`, `register_interest(…)`, `keep(remote, consumer,
commit, source_checkout)`, `release(…)`. `keep` copies a commit the mirror
  lacks from the named checkout by fetching, from that checkout, a ref of it
  that reaches the commit (read-only for the checkout: `upload-pack` writes
  nothing), then pins it under `<N>/keep/`. As implemented (amended in RSF-M1
  stage 2, approved 2026-11-24 by operator, relayed by fm-mgr): `keep` and `release` take the
  consumer's own key (`keep(remote, consumer, commit, key,
source_checkout)`, `release(remote, consumer, key)`); the pin
  `<N>/keep/<consumer>/<commit>` stays while any key of that consumer holds
  the commit; the ref copied from the checkout is the first of its refs that
  contains the commit, else `HEAD` (as amended in RSF-M1 for the keep copy,
  _Approved 2026-12-01 by ZK (amendment 37, the keep copy)._, it is copied without a staging ref; see
  below); a consumer is named by 1 to 64
  lowercase letters, digits, `-` and `_`; an interest is registered for a
  time-to-live and can be withdrawn (`release_interest`). `keep`, `release`
  and a round's re-pinning of one remote run one at a time, each holding
  the remote's guard across its store and mirror steps (amended in RSF-M1
  stage 3 from the stage 2 review, approved 2026-11-24 by operator, relayed by fm-mgr): otherwise a
  `release` under one key could find no other key holding a commit, a
  concurrent `keep` under another key pin and record it, and the release
  delete the pin, leaving a kept commit without its ref.
  The keep copy (amendment 37: decided 2026-11-29 by operator, relayed by
  fm-mgr, from
  `issues/2026-11-24-a-keeps-copy-into-a-blob-less-mirror-fails-on-a-delta-against-a-blob-it-lacks.org`;
  the details below amended in RSF-M1, _Approved 2026-12-01 by ZK (amendment 37, the keep copy)._): a
  keep is as robust as possible, works offline and spends no bandwidth where
  the checkout suffices, in three steps under the mirror's lock.
  1. **The checkout, whole.** `git fetch-pack` without `--thin`, in the
     mirror, asks the checkout for the ref above
     (<https://git-scm.com/docs/git-fetch-pack>). The pack is not thin, so no
     delta in it is based on an object the mirror lacks; `git fetch` always
     asks for a thin pack, and a blob-less mirror lacks the old version of a
     changed file. `--keep` with `-c fetch.unpackLimit=0` stores the pack
     through `index-pack`, which writes nothing until the whole pack is in,
     and marks it with no `.keep` file (one `--keep` with a nonzero unpack
     limit leaves a `.keep` file that only `git fetch` removes, locking the
     pack against every repack; measured on Git 2.54.0). `fetch-pack` writes
     no ref and no `FETCH_HEAD`, so the copy needs no staging ref: the pin is
     the only ref a keep writes.
  2. **The upstream, for what the checkout could not supply.** When the copy
     fails or leaves the commit's closure incomplete (a blob-less checkout
     lacks the blobs its own promisor remote promised, and its `upload-pack`
     runs without lazy fetch; a shallow checkout sends a pack that lacks the
     commits before its boundary, which Git takes without complaint), a
     mirror whose `extensions.partialClone` is `origin` (a blob-less
     daemon-owned mirror, or a pool) fetches the commit from `origin`
     (`fetch … --refmap= origin <commit>`, with `--quiet`, `--no-tags`,
     `--no-write-fetch-head`, `--no-auto-gc`, `--no-auto-maintenance` and
     `--no-recurse-submodules`), with
     `-c remote.origin.partialclonefilter=blob:none` before `fetch` when the
     mirror is blob-less (the test of § "Reprobuild clone-cache mode",
     rule 2) and unfiltered in a full pool, as its rounds are. It negotiates
     with the mirror's refs, so it sends the commits and trees the mirror
     lacks; blob-less, it sends no blob, so no delta is based on one the
     mirror lacks, the commit's blobs stay promised, and Git records no
     filter. It writes no ref and no `FETCH_HEAD`, runs with the round's
     transport (the effective SSH command, the copied transport settings
     the mirror's configuration includes, the password of a fetch URL
     passed to the process alone as a round passes it) and the fetch
     timeout, and in a pool is bounded as every process under the pool's
     lock is (rule 5). A multi-tenant fetcher never takes this step: its
     mirrors are full and every fetch of its is vetted. A commit the
     upstream does not hold, in a checkout that lacks part of what it
     reaches, cannot be kept: the keep fails and pins nothing.
  3. **Always verified.** A commit counts as held, before the copy as after
     each step, only when the mirror holds the commit object and
     `rev-list --quiet --objects --missing=allow-promisor <commit>`, with
     `--not --glob=<N>/heads/*` and `GIT_NO_LAZY_FETCH=1`, succeeds: every
     object the commit reaches that no branch the fetcher fetched reaches is present,
     or was promised by a promisor pack. The commit object is checked on its
     own because `rev-list` passes over a missing commit named on its
     command line under that option (measured on Git 2.54.0). The branches'
     closures are complete, as Git's own connectivity check takes every
     ref's to be; pins are not trusted, since a keep before this check could
     pin an incomplete commit. So a commit object that a failed copy left
     loose (a thin copy's `unpack-objects` wrote it as it went) is treated
     as absent: a keep naming a checkout copies it again, one naming none
     fails, and neither pins it.
     Two cases stay open by design: a commit missing from both the upstream
     and the checkout cannot be kept, and the keep reports it; and pins
     made before this check are not re-verified on their own, only when a
     later keep names the commit again. _Approved 2026-12-01 by ZK
     (amendment 37's open cases)._
  4. **Outcome and re-pinning.** The outcome says which step held the
     commit (`Pinned`, already held; `CopiedFromCheckout`;
     `CompletedFromUpstream`). A round's re-pinning (§ "Reprobuild
     clone-cache mode", rule 3) copies from the remote's other mirror the
     same way, step 2 included when that mirror could not supply the commit
     whole, and verifies the same way.

- `MirrorReader::ahead_behind(a, b)`, the counts
  `git rev-list --left-right --count a...b` prints, and
  `MirrorReader::contains(tip, commit)`, whether `commit` is reachable from
  `tip` (`merge-base --is-ancestor`). Each answers _unknown_ rather than an
  error when either commit is not in the mirror, so a consumer can tell "not
  fetched yet" from "not contained". These are the Git-visible relations that
  badges, the feed and the promotion monitor need, computed once in the
  mirror. No consumer runs Git of its own for them. (Answered 2026-11-26 to
  the promotion monitor; planned wording _Approved 2026-12-01 by ZK (the 2026-11-26 RSF-M2/M3 wording)._; implemented in
  RSF-M2.) As implemented (amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): both answer `Ok(None)` for unknown, `Ok(Some(..))` for an answer
  and an error only for a revision that is not one (empty, or starting with
  `-`) or a read that failed otherwise; a commit counts as held when the
  mirror, or the reader's transient checkout alternate, has it; neither
  fetches lazily, whatever the reader was asked; `contains` tells "no"
  (`merge-base --is-ancestor` exiting 1, which `GitFailure::exit_code`
  carries) from a failure, and a commit contains itself.

Notifications are not durable. The durable state is current tips plus
`generation`; a consumer that must not miss a change keeps its own memory (the
last generation, or the last tips, it processed — as the feed already keeps
`workspace_feed_refs`) and reconciles against the store when it starts and
when its receiver lags. This keeps the fetcher free of per-consumer cursors.

Surfaces: `ah workspace repos` ([Workspaces.md](Workspaces.md#ah-workspace-repos))
gains each repository's remote state (default branch and tip, `confirmed_at`,
state and error); `--format json` carries the same fields. As implemented
(amended in RSF-M1 stage 4, approved 2026-11-24 by operator, relayed by fm-mgr): each remote of the
report has a `fetcher` object with `state`, `error`, `default_branch`,
`default_tip`, `confirmed_at`, `last_attempt_at`, `next_due_at`, `tier` and
`refreshing` (false when the configuration has background fetching off or
refused), `null` when the fetcher has no model of the remote; the command reads
the daemon's database read-only and identifies each checkout remote as a round
does (the canonical form of the URL Git fetches, § "Terms"), so a remote the
fetcher models through another checkout is shown too, preferring the
organization whose checkout mapping names this checkout; and every remote URL
it prints, the existing `url` field included, has its user info removed.

## Consumers

### Badge merge detection (Public-Telemetry-Badges M6, the periodic detector)

`Serves: RSF-AREQ2, RSF-AREQ5`

The rule is badges' own ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md)
§1 item 5, "Merges observed in Git") and is implemented once in
`ah-badge-attribution`, shared by the finalization check and this detector so
they cannot disagree: the deciding commit `D`, then the checks `ancestor`,
`patch_ids` and `combined_patch_id` against `B = merge-base(H, D)`.

**Which branch decides** (approved 2026-11-19 by operator, relayed by fm-mgr):
the request's **target (base) branch**, recorded from the forge command that
named it (`gh pr create --base`, `SessionPullRequestBaseBranch`), with the
remote's **default branch** as the fallback when no base was recorded or the
remote has no such branch. It is the same rule, and the same single function
(`ah_badge_attribution::merge::deciding_commit`), the finalization check uses;
the periodic detector gives it the fetcher's model of the remote (the branch
tips and default branch the last round confirmed) where the finalization check
gives it the checkout's remote-tracking refs.

The periodic detector is a fetcher consumer in the daemon (and in a
single-tenant server, the same binary):

1. **Candidates**: the open requests of the owners of sessions recorded on
   this machine, folded from their stored session events as the finalization
   check folds them (opened by an owner's session, not merged or observed
   merged, each with its latest non-empty head `H` and latest recorded base),
   younger than the badge's longest window (90 days). A request whose head is
   empty (merged by number) is left to the forge webhook.
2. **Mapping**: a candidate's `repo_fingerprint` is matched to the remote whose
   canonical form fingerprints to it (computed by the consumer, not stored by
   the fetcher).
3. **Retention and interest**: when a candidate appears the consumer registers
   interest in its remote and `keep`s `H` (from the session's checkout when the
   remote lacks it, e.g. a branch pushed only to a fork, or since deleted), so
   the check still works after the head branch is deleted on merge. Both are
   released when the request is observed merged or ages out. As implemented
   (amended in badge M6, approved 2026-11-24 by operator, relayed by fm-mgr): the checkout `H` is copied
   from is a checkout this machine maps to the remote
   (`repository_checkout_remotes`), the first that gives it, since the fold
   does not say which session's checkout saw the head; the interest's
   time-to-live is the time left until the request is 90 days old (at least
   an hour); the interest and keep keys are a digest of the candidate's
   owner, fingerprint, forge and number, so the fetcher's tables hold neither
   in the clear; and both are also released when the request leaves the
   candidates otherwise (a session merged or observed it, its session was
   deleted). Each full pass also releases every interest and keep of the
   `badges` consumer that no watched candidate holds, so those of a request
   that left the candidates while the consumer was not running (it
   remembers what it registered in its process alone) are released after a
   restart. A candidate whose latest head changes has its keep moved to the
   new head.
4. **Trigger**: a `RemoteChanged` whose branch changes include the deciding
   branch of one of its candidates, plus a reconciliation pass at start and
   when a candidate is added. As implemented (amended in badge M6, approved 2026-11-24 by
   operator, relayed by fm-mgr): a `RemoteChanged` of a remote with a candidate starts a
   judgment of that remote's candidates, and a full pass (the candidates
   folded again, so a request a session just opened is added) runs at start,
   every minute, and when the receiver lagged; a candidate is judged again
   only when its deciding commit `D`, read from the model, differs from the
   one it was last judged against, which is the same as its deciding branch
   having moved; also when its latest head or recorded base changed, and
   when its last judgment could not be made (its head was in neither the
   mirror nor the checkout, or a check failed, a `merge-base` that found no
   common history excepted), which is never taken as "not merged". The
   consumer keeps that memory in the process alone: after a restart every
   candidate is judged once more.
5. **Judge** each candidate of that remote against the new `D`. Blinded patch
   ids of the deciding branch's commits are cached per `(remote, commit)` so
   each commit is diffed once over the life of the mirror. As implemented
   (amended in badge M6, approved 2026-11-24 by operator, relayed by fm-mgr): over the life of the
   daemon process, a remote's cache cleared past 200,000 commits; the checks
   read the mirror with a checkout mapped to the remote as the transient
   alternate whenever one exists (not only when `H` is missing), so the
   blobs a blob-less mirror lacks are read from the checkout first; and the
   patch id reads (the only ones that need blobs) allow the reader's lazy
   fetch of missing objects (`MirrorReader::fetching_missing_objects`, under
   the mirror's lock), every other read never reaching the network. A
   commit's patch is read with `git log` given `--no-walk=unsorted`, `-p`,
   `-r`, `-M`, `--root`, `--src-prefix=a/`, `--dst-prefix=b/`,
   `--no-relative`, `--diff-algorithm=myers`, `--unified=3`,
   `--inter-hunk-context=0` and `--ignore-submodules=all` (a reader
   pipes no input to `diff-tree --stdin`), which gives the patch id
   `diff-tree -p -r -M --root` gives whatever the user's diff settings (the
   porcelain `log` reads `diff.algorithm`, `diff.context` and
   `diff.interHunkContext`, which the plumbing ignores, so each is named at
   its default). The read also takes `--no-show-signature` (amended in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr): the porcelain `log` honours a user's
   `log.showSignature = true` and would run `gpg` or `ssh-keygen` on every
   signed commit it reads.
6. **Emit** a merge observation for each request judged merged, with the
   fields `SessionPullRequestMergeObserved` carries except the session:
   `repo_fingerprint`, `forge_kind`, `pr_number`, `head_sha`, `evidence` and
   `timestamp` (when the round that showed the merge confirmed it). As
   implemented (amended in badge M6, approved 2026-11-24 by operator, relayed by fm-mgr): `timestamp` is
   the remote's `confirmed_at` when the judgment ran; a remote no round has
   confirmed decides nothing.

**Where a session-less observation is recorded** (approved 2026-11-19 by
operator, relayed by fm-mgr: option (a)): it is not a session event. The daemon
applies it to its own ledger through the same update-only rule the session
event uses; where the user's badge ledger is remote (hosted), the daemon sends
it to the authenticated route `POST /api/v1/user/badge-observations`, which
applies the same rule to the caller's own rows only and carries only the
blinded fields above, which the badge spec already lets leave the machine
(RSF-AREQ5). The rule and the route are specified in
[Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §2 item 2 and §
"HTTP Endpoints & Caching Contract".

### Workspace feed commit producer

`Serves: RSF-AREQ2`

The feed stops fetching. Its producer subscribes to `RemoteChanged` for the
remotes of enrolled workspaces, compares the branches its declarations `track`
with its own `workspace_feed_refs`, and computes "newly reachable" commits and
path events with `MirrorReader` against the fetcher's mirror instead of its
own cache. Its exactly-once guarantees, baselines and event derivation are
unchanged; its `workspace-feed/` cache directory is retired (deleted at the
first start that runs the fetcher). Because the fetcher fetches every branch
and keeps abandoned tips only while a ref holds them, the feed `keep`s every
tip it records (the boundaries of its `rev-list --not`), replacing the
"automatic gc off forever" rule of its own cache.

As implemented (amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._):

- **When it records.** The consumer task records every declared repository
  from the model at once, then the repositories of a remote whose
  `RemoteChanged` arrives (declaring again first when the last declarations
  did not name the remote), and every repository again every `interval`
  and when its receiver lagged. It asks for no round: the scheduler fetches.
  A caller outside the task (`CommitProducer::sweep`, used by tests) asks the
  fetcher for one round of each remote and then records.
- **What it reads.** A repository's remote is the one the fetcher registers
  for the URL its membership gives (the same identity, § "Terms"); a remote
  the model does not have, or whose state is not `ok` (`pending` included), is
  reported with its state and the fetcher's reason, and nothing is recorded.
  The tips of the tracked branches come from `repository_remote_branches` and
  are checked to be in the mirror (`rev-parse --verify`) before use. Path
  derivation reads blobs through a reader that may fetch missing ones (a
  blob-less mirror on a user's machine, under the mirror's lock); a
  multi-tenant reader never does.
- **Keeps.** The consumer name is `workspace-feed`; each tracked branch of
  each workspace's repository has its own key (a digest of the organization,
  workspace, repository and branch, so the fetcher's tables hold none of
  them in the clear). A baseline keeps every tip it records; a recorded ref
  update releases the branch's key and keeps the new tip (a deleted branch
  only releases). A keep that fails is logged: the next update whose
  boundary is then gone records, by identity at most once, commits a walk
  bounded by it would have skipped.
- **Cadence and switch.** `repository-fetcher.interval` replaces
  `workspace_feed_sweep_interval`. A server whose fetcher is off
  (`repository-fetcher.enabled = false`), or that runs none, starts no
  producer.

### Promotion monitor (plugin capability `repositories.read`, RSF-M3)

✓ The read-only query and interest registration are implemented (RSF-M3,
2026-11-30); the promotion monitor's use of them is implemented (PMON-M6,
2026-12-05). Decided
2026-11-26 by operator. _Approved 2026-12-01 by ZK (RSF-M3 wording on plugin protocol 1.7)._ The "as implemented"
amendments below: _Approved 2026-12-01 by ZK (the RSF-M3 amendments as built)._

The promotion monitor (the Agent Harbor PMON plugin) reads Git-visible facts,
such as branches, tips, default branch, freshness and ahead/behind, from the
fetcher's model instead of fetching on its own. It does this through a new host
capability, `repositories.read`, in plugin protocol 1.7
([Plugin-Framework.md](Plugin-Framework.md#repositories-read); planned as
1.6, numbered 1.7 because the core providers took 1.6 first).

- **Tenant-scoped.** The server answers each query from the fetcher's model of
  the calling plugin's tenant. The tenant maps to an organization, and the
  plugin never names one. Like `sessions.read`, the capability is granted per
  `(tenant, plugin)`, is never implied, and is denied on the shared tier.
- **Read-only.** A query names a repository by forge URL. The capability
  canonicalizes the URL (§ "Terms") and answers the remotes of that canonical
  form (`by_canonical`). For each, it answers the default branch and tip, the
  branches, `state`, the error with user info removed, and `confirmed_at`. It
  also answers the ahead/behind and containment relations above for named
  branches or commits of that remote. Nothing else of the mirror is exposed:
  no object content, diff or arbitrary Git command.
- **Interest by forge URL.** A plugin may register interest in a repository by
  forge URL, but only for the repositories its own options for that tenant
  name. The host checks this against the plugin's current, validated options;
  a URL they do not name is refused. The repository then joins the set
  (`register_remote_url`, then `FetcherService::register_interest` under the
  consumer `plugin-<plugin id>`, keyed by the canonical form, renewed while the
  options name it and released when they stop).
- **At most 200 registered repositories per plugin per tenant.** The capability
  layer counts the consumer's live interests and refuses the 201st, naming the
  limit. The fetcher crate has no per-consumer cap.
- **Before RSF-M2** a multi-tenant server runs no fetcher, so there the
  capability answers that repository state is unavailable rather than empty.
  Private repositories on such a server need RSF-M2's per-tenant credentials.
  A repository the fetcher has not fetched yet answers "not fetched yet", not
  an empty repository.

As implemented, the details the text above left open (amended in
RSF-M3; _Approved 2026-12-01 by ZK (the RSF-M3 amendments as built)._):

- **The query** is one `repositories/query` naming the URL (at most 2048
  bytes) and up to 64 relations, answered by one `repositories/result`
  (`ah_plugin_protocol::repositories`; the core's side in
  `ah-rest-server/src/plugin_repositories.rs`). A URL with no canonical form
  (a local path, `file://`) is refused as `invalid`: the capability names
  forge repositories, so a local-path remote of the model is never reachable
  through it.
- **A relation's revisions** are a branch of that remote as the model names
  it (resolved to its tip from `repository_remote_branches`) or a full commit
  id (40 or 64 hexadecimal digits). Only such a commit id or a tip read from
  the model reaches `MirrorReader::ahead_behind` or `contains`, so a plugin
  can pass no revision expression and no option to Git; any other revision
  answers unknown. Each relation is answered per remote, and a remote no
  round has confirmed answers every relation unknown without opening its
  mirror.
- **What a remote shows:** `state`, `error` (the stored error with the user
  info of every `scheme://user[:password]@host` URL in it removed, the
  redaction `ah workspace repos` applies, now
  `ah_git_remote_identity::redact_user_info_in_text`), `confirmedAt`,
  `defaultBranch`, `defaultTip`, and `branches`, at most 1000 by name with
  `branchesTruncated` when there are more. Not its URLs, identifier, mirror
  kind, tier or schedule.
- **"Not fetched yet"** is `fetched: false` on an answer: no remote of that
  canonical form in the tenant's model, or none confirmed by a round yet (a
  remote whose rounds all failed is listed with its state and error).
  **"Unavailable"** is the `unavailable` refusal where no fetcher runs (it is
  disabled, or the server has no state directory); since RSF-M2 a
  multi-tenant server with a state directory runs one.
- **Codes:** `not-granted`, `shared-tier`, `invalid`, `unavailable`, `failed`
  (the reason in the server log only).

Decided: an option field names a repository when the option's schema marks
it with `"format": "repository-url"`. _Approved 2026-11-30 by ZK (option fields that name repositories are marked format: repository-url)._ The 200 cap counts per tenant: per
plugin per tenant, the consumer `plugin-<id>`'s live interests in that
tenant's organization's model, so one tenant at 200 does not limit another.
_Approved 2026-11-30 by ZK (the 200-repository cap counts per tenant)._

Interest as implemented, the details the decisions left open (amended in
RSF-M3; _Approved 2026-12-01 by ZK (the RSF-M3 amendments as built)._):

- **The request** is one `repositories/register` naming the URL, answered
  by one `repositories/register-result` with the canonical form or an error
  (`not-granted`, `shared-tier`, `invalid`, `not-named`, `limit`,
  `unavailable`, `failed`). It needs the `repositories.read` grant; there is
  no separate grant for interest.
- **"Named by the options"** is checked by the core against the option
  values the plugin host was last given for that tenant (the host
  enablement file: the projection of `extensions.<plugin>.options` plus
  every `plugin/options` sent since) and the option declarations of the
  plugin's manifest in that tenant's `hello`: each configured value the
  option's type accepts (else its default, as the host resolves it), and in
  it the string values at the places of a `json` option's schema marked
  `format: repository-url` (through `properties`, `additionalProperties`,
  `items`, `prefixItems` and `anyOf`/`oneOf`/`allOf`; `$ref` is not
  followed, and a key `patternProperties` may govern is not read), compared
  by canonical form. A `string` option has no schema and cannot be marked; a
  plugin wraps a single URL in a `json` option whose schema is
  `{ "type": "string", "format": "repository-url" }`. The format is an
  annotation at option validation (neither the Rust nor the TypeScript
  validator asserts formats); a URL with no canonical form is refused when
  registered (`invalid`) and is never named.
- **Registration** is `register_url(org, canonical key, url)` (the URL as the
  plugin wrote it; there is no credential reference, so a private
  repository is fetched only if the tenant's enrolment also names it) and
  `FetcherService::register_interest` under `plugin-<id>` keyed by the
  canonical form, for one hour. A plugin id that cannot make a consumer name
  (1 to 64 lowercase letters, digits, `-` and `_` with the prefix) is
  `invalid`.
- **The count** is the consumer's live interests in the tenant's
  organization (`RepositoryFetcher::live_interests_of`), not counting the
  repository asked (renewing one held is not a new one); registrations are
  serialized in the server so two cannot both pass the cap.
- **Renewal and release** (`reconcile_plugin_interests`): every 15 minutes
  and after a configuration reload changes a plugin's options, each interest
  this server registered is renewed for another hour while the options name
  the repository and released when they stop (also when the plugin is
  disabled, since its options are then gone). Which interests a server
  registered is kept in memory: after a restart the stored ones lapse within
  the hour unless the plugin registers them again.

### Promotion monitor, part two: prefixes, comparisons and change notices (RSF-M4)

✓ Implemented 2026-12-01 (RSF-M4, plugin protocol 1.8); the promotion
monitor's use of it is implemented (PMON-M6, 2026-12-05). The direction (a branch-prefix
filter, a comparison call and a change notification, as the promotion
monitor's decision 3 of 2026-11-26 asked):
_Approved 2026-12-01 by ZK (RSF-M4: build the prefix filter, the compare call and repositories/changed)._
The details below: _Approved 2026-12-03 by ZK (RSF-M4 repositories.read prefix, compare and change notices)._

RSF-M3 answers one repository's branches and named relations. A monitor
that shows the state of a promotion needs three more Git-visible facts
without running Git or polling: the branches whose names start with a
prefix (for example the `agents-to-dev-*` branches), for each of them how
many commits the base branch lacks and when its tip was committed, and a
notice when one of a repository's branches moves. RSF-M4 adds them to
`repositories.read`, with the same grant, tenant scope and refusals; no new
capability and no new grant.

- **Branch prefix.** `repositories/query` takes an optional `branchPrefix`
  (at most 255 bytes). With it, `branches` holds only the branches whose
  names start with it, at most 1000 by name, with `branchesTruncated` when
  more match. Without it the answer is RSF-M3's.
- **Compare.** `repositories/compare` names a repository by forge URL, a
  `base` revision, and the heads to compare with it: a list of revisions
  (at most 64) or a `branchPrefix` (the matching branches, at most 1000 by
  name, `truncated` when more match), not both. Revisions resolve as
  RSF-M3's relations do: a branch of that remote as the model names it or a
  full commit id; anything else answers unknown and never reaches Git. It is
  answered by one `repositories/compare-result` per request: for each remote
  of the canonical form, the base's resolved tip and, per head, `known`,
  `ahead` (commits the head has and the base lacks), `behind` (commits the
  base has and the head lacks) and `committedAt` (the head tip's committer
  date). The server computes these through `MirrorReader` (`rev-list
--left-right --count`, `log -1 --format=%cI`) with only model tips or full
  commit ids passed; the plugin runs no Git, and nothing of a commit beyond
  its committer date is returned (no author, message or content).
- **Change notices.** `repositories/changed` is a notification from the core
  through the host to the plugin's worker (`ctx.repositories.onChanged`),
  sent for each `RepositoryEvent` of a remote whose canonical form the
  plugin holds a live interest in for that tenant: the canonical form, the
  model's `generation`, the names of the branches created, moved or deleted
  (with their old and new tips), whether the default branch or its tip
  changed, and the remote's `state` when only the state changed. It goes
  only to the worker of the tenant whose organization's model changed. It
  is not durable: a notice the host could not deliver (no worker running,
  a full queue) is dropped, so a plugin reads again when it starts and
  whenever it suspects a gap; a notice is a hint to re-read, never the
  state itself.
- **Refusals** are RSF-M3's (`not-granted`, `shared-tier`, `invalid`,
  `unavailable`, `failed`); `invalid` also covers a compare with both or
  neither of `heads` and `branchPrefix`, more than 64 heads, or a prefix
  over 255 bytes. A core of protocol 1.7 or older drops `repositories/compare`
  as an unknown method (the host answers `unavailable` at its timeout) and
  sends no notices.

As implemented, the details the text above left open (amended in RSF-M4;
_Approved 2026-12-03 by ZK (RSF-M4 repositories.read prefix, compare and change notices)._):

- **The prefix** is compared byte for byte with the start of each branch
  name, as Git compares ref names; the empty prefix lists every branch. It
  narrows `branches` only: a query's relations still resolve against every
  branch of the model.
- **The comparison's answer** is `repositories/compare-result` with
  `canonical` and `fetched` as a query's answer has them (`fetched: false` is
  "not fetched yet"), and per remote `baseTip` (absent when the base names
  no branch of the model and is no full commit id; every head is then
  unknown and Git is not run), `heads` (each
  `{ head, known, ahead?, behind?, committedAt? }`, the three set only when
  `known`, in the order listed or by name for a prefix) and `truncated`. A remote no round has
  confirmed answers every head unknown without opening its mirror, and a
  full commit id the mirror does not hold answers unknown. `heads: []` is a
  valid comparison of no heads. `invalid` also covers an empty base or
  head, or one over 255 bytes (the relations' revision limit).
- **The Git commands** (`MirrorReader::compare`): one
  `git log --no-walk=unsorted --ignore-missing --format='%H %cI'` over every
  resolved head gives which of them the mirror holds and their committer dates, then
  one `git rev-list --left-right --count <head>...<base>` per held head
  (`ahead` the left count, `behind` the right). The text above names
  `log -1`; the batched `log` reads the same date, `%cI`, with one process
  for up to 1000 heads instead of one per head. Only model tips and full
  commit ids are arguments; nothing is fetched.
- **The notice** is `repositories/changed` with `plugin` (the addressee),
  `canonical`, `generation` (the model's generation after a model change;
  the remote's current one for a state change), `branches` (each
  `{ name, old?, new? }`, by name; `old` absent for a created branch, `new` for a
  deleted one), `defaultChanged` (true when the default branch or its tip
  changed) and `state` (only when the state alone changed; the error text
  is not sent). The host hands the worker the notice without `plugin`.
- **Who receives it**: for each `RepositoryEvent`, the plugins whose
  consumer `plugin-<id>` holds a live (unexpired) interest keyed by the
  changed remote's canonical form in that organization's model
  (`RepositoryFetcher::live_interests_in`; an interest a previous server
  process registered counts until it lapses), each tagged with that
  organization's tenant (`t1` for tenant zero). The supervisor writes it
  only to a running host generation whose `hello` for that tenant granted
  the plugin `repositories.read`, and the host passes it only to that
  tenant's worker of the plugin when the tenant has the plugin enabled and
  the broker grants the capability. A remote with no canonical form sends
  none.
- **Not durable, concretely**: an event the server's subscription lagged
  past, a notice sent while no host generation runs (dropped when the next
  one starts), one past 1024 waiting in the supervisor, and one for no
  running worker are dropped.
- **The host checks first**: a prefix that is not a string of at most 255
  bytes, and a comparison without a base of 1 to 255 bytes and exactly one
  of at most 64 heads (each 1 to 255 bytes) and a prefix, are refused
  `invalid` by the host without asking the core; the core checks them
  again.

### Later consumers (not in the first milestones)

Named starting point staleness (`GitLsRemote` in
`crates/ah-named-starting-points/src/stale.rs`), Layer-4 tracked-ref
maintenance (`crates/ah-starting-point/src/branch_maintenance.rs`), branch
pickers in the TUI and WebUI, and "your checkout is behind" indicators read
the model instead of running `ls-remote`. Each moves when its own milestone
touches it.

◐ [VCS activity metrics](VCS-Activity-Metrics.md) (VAM-M1 implemented, local
only) count every author's commits and lines from the mirrors' branches, as
a consumer started beside the badge detector (`ah_rest_server::vcs_activity_consumer`).

## Privacy

`Serves: RSF-AREQ5`

- The model and mirrors are local to the machine that fetched them: the daemon
  database and a `0700` state directory, or, in Reprobuild clone-cache mode,
  the user's own pools. The fetcher sends nothing anywhere but Git's own
  traffic to each remote.
- What leaves the machine is decided by each consumer's spec; the fetcher adds
  no upload path. For badges, only the blinded merge observation above.
- URLs are stored and logged with user info removed; a credential embedded in
  a remote URL is used by Git but never written to the store or a log.
- Periodic fetching is itself visible to the forge: each round is an
  authenticated Git access in the forge's logs (an organization audit log can
  list them per SSH key or token), and counts against rate limits. This is why
  dormant remotes are fetched hourly and why `enabled` and `exclude` exist.

## Open Questions

> **To verify — Reprobuild's pool lock as an interface.** Rule 5 relies on
> Reprobuild's per-entry cross-process lock. `reprobuild-pm`
> `spec/Workspace-And-Develop-Mode.md` requires the lock ("serialized per cache
> entry via a cross-process file lock") but names neither its path nor its
> primitive; today they are an implementation fact of Reprobuild (an exclusive
> `flock` on the sibling file `<pool>.repro-lock`, `cacheEntryLockPath` in
> `libs/repro_workspace_vcs/src/shared_clones.nim`; on Windows an open with no
> sharing). Before RSF-M1 builds on
> it, the path and primitive on each platform should become a stated contract
> in Reprobuild's spec. RSF-M1 stage 3 implements rule 5 against that reading
> and asked for the contract, with the hold bounds and a reserved ref
> namespace for foreign writers, in `reprobuild-pm`
> `issues/2026-11-21-the-shared-clone-pool-lock-and-foreign-refs-in-a-pool-are-not-a-stated-interface.md`.

## Implementation

◐ In progress (RSF-M1 complete; RSF-M2 implemented: the multi-tenant mode with
per-tenant credentials, `credentials.rs` and the anonymous `base_runner`, the
reader relations in `reader.rs`, the server's `server_fetcher_parts` and
`StoreCredentials` in `ah-rest-server/src/repository_fetcher.rs`, and the
workspace feed's producer on the fetcher in `ah-rest-server/src/workspace_feed.rs`
and `workspace_feed_sweep.rs`; RSF-M3 in progress: the `repositories.read`
query and interest registration in `ah-plugin-protocol/src/repositories.rs`
(and `repository_url_values` in `plugin_options.rs`) and
`ah-rest-server/src/plugin_repositories.rs`, answered by the plugin host
supervisor from the fetcher service `server.rs` registers, with the interest
renewal task beside it, and the JavaScript host's `ctx.repositories.query`
and `ctx.repositories.registerInterest`). Crate `crates/ah-repository-fetcher` (the
git runner, URL policies, egress vetting and pinning moved from
`ah-rest-server/src/workspace_feed.rs`, with `HostResolver` and the outbound
allow-list passed in; the mirror-location abstraction with the daemon-owned
and Reprobuild-pool (`reprobuild.rs`, stage 3; `pool_is_blob_less` and the blob-less pool's fetch, amendment 35) implementations; `set.rs`,
`scheduler.rs`, `reader.rs`, `keeps.rs` and `config.rs` of stage 2; the
typed `mirror-location` choice in `FetcherConfig`), the store in `ah-local-db`
(`repository_fetcher.rs`), wiring in `ah-rest-server`
(`repository_fetcher.rs`: the set's sources and the start; `server.rs`
dependency task `REPOSITORY_FETCHER`; the finalization nudge in
`session_git::record_session`; stage 4's
`apply_repository_fetcher_settings` and the multi-tenant refusal
`check_repository_fetcher_deployment`, used by the TOML loader in
`config.rs` and at boot in `server.rs`). The configuration (stage 4): the
section type, its validation and the daemon's reader in
`ah-config-types/src/repository_fetcher.rs`, the fourteen `TrustedScopesOnly`
keys in `policy_floor.rs`, the schema in `config-core` (`schema.rs`,
`build.rs`, `specs/config.schema.expected.json`), and the daemon's use in
`ah-cli/src/repository_fetcher_config.rs` and `daemon/runtime.rs`; the
surface in `ah-cli/src/workspace_cmd.rs` (`run_repos`). The canonicalization lives in the
std-only crate `ah-git-remote-identity` (re-exported by
`ah-badge-attribution`), and the outbound address policy moved from
`ah-rest-server` to the std-only crate `ah-outbound-address` (re-exported as
`ah_rest_server::outbound_address`), so the fetcher depends on neither the
badges crate nor the REST server.

## Key Integration Tests

Planned in the [milestone file](../milestones/2026-11-19-Repository-State-Fetcher.milestones.org);
every test uses real repositories and local bare remotes (`file://` and plain
paths, with `insteadOf` where a test needs a remote with a canonical form), no
network. The Reprobuild clone-cache tests use a fixture pool laid out and
configured as Reprobuild's spec describes, and need no Reprobuild install.

## Cross-references

- [Workspace-Feed.md](Workspace-Feed.md) — the first consumer; its fetch half moves here.
- [Workspaces.md](Workspaces.md) — detection, enrollment and `ah workspace repos`.
- [Workspace-Repositories.md](Workspace-Repositories.md#project-materializer-protocol) — tracked branches.
- [Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) — merge detection and the session-less observation route.
- [Configuration.md](Configuration.md#repository-fetcher-section) — `[repository-fetcher]`.
- [Local-Mode.md](Local-Mode.md) — the daemon's subsystems.
- [Auto-Daemonization.md](Auto-Daemonization.md) — the daemon's environment and idle shutdown.
- [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md) — the multi-tenant mode's credential and network rules.
- [VCS-Activity-Metrics.md](VCS-Activity-Metrics.md) — a planned consumer: per-author commit and line metrics.
