---
title: Local State Isolation and Coexistence
status: Draft
last_updated: 2026-10-24
---

# Local State Isolation and Coexistence

> **Status:** ☐ Planned. Milestones DBISO-M1 to DBISO-M8 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> DBISO-AREQ1 is the operator's requirement. DBISO-AREQ2 to DBISO-AREQ13 are
> `[status:proposed]` until the operator confirms them. The code this spec
> builds on was read on `agents` @ `5296e9b57` on 2026-10-24.

## Overview

Every Agent Harbor (AH) build on a machine writes local state: the daemon
database (`daemon.sqlite`), the CLI state database (`state.db`), key files,
recordings, the daemon's PID file and sockets. Each database carries a
migration history that the shared runner checks on every open
([Database-Migrations.md](../docs/Database-Migrations.md)). The runner refuses
a history it does not recognise, and that refusal is correct: the alternative
is running code against a schema it was not written for.

The refusal becomes an outage when a build that is not the installed release
writes the installed release's files. A development build, a test, or a
different release can each record migrations the installed release does not
embed, and from then on the installed release cannot open its own state. The
daemon does not start, launches run without the session registry, and account
selection runs without limit data
([issue](../issues/2026-10-24-account-selection-runs-blind-when-the-daemon-database-cannot-be-opened.org)).

This spec defines four things that together make that outcome impossible for
a released build:

1. **Isolation.** Each build has a _build channel_, fixed when it is built.
   Builds of different channels use different state roots and different
   runtime endpoints, so a development, test or CI build never reaches a
   release build's files unless the operator asks for it.
2. **Coexistence.** When a release build still finds a history it does not
   recognise (an older machine, an explicit share, a defect), it keeps the
   original intact, rebuilds a database it can use, imports what it can read,
   and says so, naming the file and the versions.
3. **Migration discipline.** The rules release builds rely on (immutability,
   ordering, backward compatibility within a schema epoch, exact embedding)
   are enforced by checks that run in CI over the pushed range and cannot be
   skipped.
4. **Recovery.** Machines already in this state are repaired, and databases
   that were moved aside by hand, with or without their `-wal` and `-shm`
   siblings, can be imported.

## Authoritative Requirements

### DBISO-AREQ1: A released build always opens its own state, whatever else ran on the machine

Operator requirement (2026-10-24), verbatim: "We need to find a solution that
would ensure that this never happens again in real releases of the product."

Stated as an outcome: a released build of AH is never left unable to open its
own local state because another build (a development, test or CI build, or an
older or newer release) used the same machine. A "released build" is any
`release`-channel build ([§ Build channels](#build-channels)), including the
Nix packages of integration commits that fleets pin, not only tagged releases.
Rationale:
the installed release is what operators and fleets depend on; a developer
trying a fix, a test run or a rollback must not take it down. Observed: the
end-to-end tests in DBISO-M8 run each kind of other build against the same
user account as a release build, and the release build's daemon starts and
serves its sessions afterwards in every case.

## Proposed requirements `[status:proposed]`

These are the planning agent's decomposition of DBISO-AREQ1, written from the
root-cause investigation of 2026-10-24. They become authoritative
requirements once the operator confirms them.

### DBISO-AREQ2: Non-release builds never touch release state by default

A development, test or CI build reads and writes none of a release build's
state (any database, key file, recording, log, PID file, socket or lock)
unless the operator explicitly asks it to. This holds whatever the working
directory, and when the launching process strips AH's environment variables
(as `ah agent start` does for the agents it launches). Rationale: every
lockout observed so far began with a non-release build opening the default
paths. Observed: a dev build run from a directory outside any checkout, with
`AH_HOME` and `AH_DAEMON_DB_PATH` unset, leaves every file under the release
roots byte-identical (DBISO-M8).

### DBISO-AREQ3: Sharing release state from a non-release build is explicit and cannot change the release schema

The operator can tell a non-release build to use the release state (to test a
fix against real data). The opt-in is a single documented switch; pointing a
path override such as `AH_HOME` at release state is not an opt-in. While
sharing, the non-release build applies no migration to, repairs nothing in,
and re-stamps nothing in the release databases. Rationale: sharing is
sometimes necessary, but it must not be able to recreate the lockout.
Observed: a dev build with an unreleased migration, run with the opt-in,
refuses to write the release daemon database and names the pending version,
and the release build opens the database unchanged afterwards.

### DBISO-AREQ4: Tests never fall back to a real home directory (non-negotiable constraint)

A test process that has not been given an explicit state location fails
loudly instead of resolving any default under the real home directory, for
every channel. Rationale: a test that opened the default daemon database
(fixed in `cf041c4e6`) is one of the recorded writers. Labelled a
non-negotiable constraint because the means (refuse, never default) is the
requirement. Observed: a test that clears its explicit root and opens the
default store gets a typed error, and no file appears under the real home.

### DBISO-AREQ5: A release build that meets an unrecognized history keeps working and loses nothing

When a release build finds migrations in one of its databases that it does
not recognise (missing, modified or back-dated versions, or a database
created by another channel), it neither modifies that database's contents
nor refuses to work. It preserves the original byte for byte, continues on a
database it can use, and carries over every row it can interpret. Rationale:
refusing is safe for the data but fatal for the operator; silently carrying on
on top of an unknown schema risks corruption. Observed: DBISO-M8's
foreign-lineage test seeds a database with another lineage's migrations and
sessions; the release daemon starts, lists the imported sessions, and the
original is found unchanged in quarantine.

### DBISO-AREQ6: Every state failure names the file, the store and the versions

Any message about a database that could not be opened, was repaired, or runs
degraded names the store (`daemon` or `state`), its absolute path, and, for a
migration mismatch, each offending version with its kind. `ah health` reports
the same for every store. Rationale: two fleet incidents were diagnosed by
guessing which of two databases had failed. Observed: tests match the exact
message lines in [§ Messages](#messages) and the `ah health` JSON fields.

### DBISO-AREQ7: Lost account-limit data is never silent

When account-limit data cannot be read, every launch that selects among
several accounts says so on stderr and in the session's selection reason;
when the data can still be read (read-only, from the original file), it is
used. Rationale: the 2026-10-24 fleet matrix picked an account at its weekly
limit because a database failure removed all limit data without a word.
Observed: with the account-limits tables unreadable, a host-home launch over
two stored accounts prints the blind-selection line; with them readable only
from the quarantined original, it avoids the account recorded at its limit.

### DBISO-AREQ8: Older and newer releases can run on the same machine

Rolling back to an earlier release, or running two releases side by side
(a second install on `PATH`, a lagging executor image, a Nix generation
rollback), leaves both able to open their state. Rationale: the 2026-10-12
lockout was a newer build locking out an installed release. Observed:
DBISO-M8 runs release N+1, then release N, then N+1 again against one state
root; all three runs start their daemons and see the sessions created by the
earlier runs that their schema can represent.

### DBISO-AREQ9: A migration that reached an integration ref is never rewritten

Once a migration file is reachable from an integration ref (`agents`, `dev`,
`stable`) or a release tag, its version, file name and normalized SQL never
change and it is never deleted. Rationale: packaged builds of integration
commits (fleet pins) apply those migrations to release state, so every
renumbering of a landed migration strands real databases. Observed: the CI
range check refuses a push that renames, renumbers, deletes or
non-comment-edits such a file, and cannot be skipped (DBISO-M5).

### DBISO-AREQ10: No migration ordering accident can reach a release

A change whose migrations would make a database created by one integration
commit unopenable by another (a version lower than an already-landed one, a
duplicate version, a version collision between branches) is refused before it
lands on `agents`, and in any case before promotion or release. Rationale:
277 ancestors of the 2026-10-24 pin produce fresh databases the pin refuses.
Observed: a pushed range that adds a back-dated migration fails the required
CI job; a merge whose two parents each add a migration fails when their
combined order is not the landing order.

### DBISO-AREQ11: A build embeds exactly the migration files in its source tree

A build's embedded migration set equals the set of migration files in the tree
it was built from, including files added since the previous incremental
build, and a build of a working tree with uncommitted changes is never a
release build. Rationale: stale embedded sets and never-committed working-tree
migrations were both observed in the investigation. Observed: adding a
migration file and rebuilding without touching any Rust source changes the
embedded set digest that `ah health` reports.

### DBISO-AREQ12: Machines already in this state are repaired without losing session history

A machine whose release databases already carry another lineage's
migrations, or whose operator moved a database aside by hand, gets back to a
working release with its session history. A moved-aside database is
importable, including the data still in its `-wal` sibling. Rationale: fleet
hosts are in this state today. Observed: DBISO-M8's recovery test imports a
moved-aside database whose newest sessions exist only in its `-wal` file, and
those sessions are listed afterwards.

### DBISO-AREQ13: Non-goal: compatibility guarantees for development state

Development-channel state is disposable. AH keeps it working (by the same
quarantine-and-rebuild as release state) but promises no forward or backward
compatibility for it, and keeps a bounded number of quarantined copies.
Rationale: dev branches legitimately rewrite unlanded migrations; carrying
release guarantees into dev roots would forbid that. Observed: the dev-channel
quarantine is pruned to its bound (DBISO-M3).

## Build channels

Serves: DBISO-AREQ2, DBISO-AREQ11.

A **build channel** is a compile-time constant of every AH binary
(`ah_domain_types::BUILD_CHANNEL`). It is never read from the environment,
the working directory or the git state at run time.

| Channel   | Which builds                                                                                                                                                                                                                       | How it is set                                                                                                                                                       |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `release` | Packaged builds produced from a committed tree: the Nix package derivations (`nix/packages.nix`, which fleet pins use) and the release workflows' installers and archives (`.github/workflows/release.yml`, `publish-release.yml`) | The packaging sets `AH_BUILD_CHANNEL=release` in the build environment; `build.rs` of `ah-domain-types` reads it and fails on a value other than `release` or `dev` |
| `dev`     | Every other build: `cargo build`, `just`, IDE builds, CI builds, test binaries, and a Nix package built from a dirty tree                                                                                                          | Default when `AH_BUILD_CHANNEL` is unset at build time. The Nix derivation sets `dev` when the flake has no `rev` (`self.dirtyRev` is set)                          |

The build script emits `cargo:rerun-if-env-changed=AH_BUILD_CHANNEL`, so an
incremental build never keeps a stale channel. The default is `dev`. A
release build mis-packaged without the variable
therefore starts on empty dev state; it never writes release state by mistake.
The channel is part of the version string, as a field after the build date
(`0.7.2-dev+5296e9b57.agents (release, 2026-10-24, channel release)`; the
first slot stays the Cargo profile, see
[Versioning-Strategy.md](Versioning-Strategy.md#version-string-formats)), of
the daemon's PID file and of the daemon handshake.

The `release` channel is not the "release build" of
[Versioning-Strategy.md § Build Identification](Versioning-Strategy.md#build-identification)
(a clean tree at an exact `vX.Y.Z` tag). Fleet pins are Nix packages of
untagged `agents` commits, and they are the builds this spec protects. A
package of a committed feature-branch tree is `release` too; if that branch
later renumbers a migration the package applied, the store becomes `foreign`
and is [repaired](#repair) (see [Open questions](#open-questions)).

A dev build also carries a **checkout id**, fixed at build time: the first 12
hex digits of the SHA-256 of the canonical absolute path of the Cargo
workspace root it was built from (for a dirty Nix build, of `self.dirtyRev`).
Two worktrees therefore never share dev state, and one worktree keeps its dev
state across rebuilds and branch switches.

The `AH_DEV_MODE` worktree suffix
([`get_worktree_suffix`](../crates/ah-domain-types/src/workspace.rs)) stops
selecting state directories and runtime endpoints. Today it is applied by
`ah_domain_types::ah_state_base_dir`, `Database::default_daemon_path`, the
daemon paths in [`ah-server/src/paths.rs`](../crates/ah-server/src/paths.rs),
the ACP socket in `ah-acp-bridge` and the Windows task-manager pipe name in
`ah_core::task_manager_wire`, and only when `AH_DEV_MODE=1` and the working
directory is inside a git worktree. It is a run-time, cwd-dependent heuristic,
which is what DBISO-AREQ2 rules out; the checkout id replaces it. `AH_DEV_MODE`
keeps its other meanings (the FS-snapshots daemon's dev socket and
`--unrestricted` gate).

### Test processes

Serves: DBISO-AREQ4.

Test processes are not a build channel; they are dev builds running under a
harness. A process is a **test process** when `AH_TEST_ISOLATION=1` or
`NEXTEST_RUN_ID` is set in its environment. cargo-nextest, which runs every
test in this workspace, sets `NEXTEST_RUN_ID` in each test process, so unit
tests, integration tests and the binaries they spawn all inherit it; the
`just test-*` recipes and the e2e harnesses export `AH_TEST_ISOLATION=1` for
runners that are not nextest. Neither variable is set through
`.cargo/config.toml` `[env]`, because Cargo applies that table to `cargo run`
as well, which would make a developer's `cargo run -p ah-cli` a test process.
`ah agent start` does not strip either variable (neither is in
`INTERNAL_ENV_VARS`).

In a test process the state resolver returns
`StateRootError::TestWithoutExplicitRoot` (naming the store and the variables
that would have set it) instead of any default, for every channel, and never
creates a directory. A shared test-environment helper gives each test an
explicit `AH_HOME`, scratch `HOME`, `_AH_TEST_HOME` and `XDG_*` directories,
and a private runtime directory (`AH_SOCKET_DIR`). Where it lives is decided
in DBISO-M2; `ah-test-paths`, which resolves build artifacts for tests today,
is the candidate.

If a launcher strips both variables anyway (a sandbox with an environment
allow-list), the process is an ordinary dev build: it resolves dev-channel
roots under whatever `HOME` it sees and still never reaches release state,
because the channel is compiled in.

## State roots

Serves: DBISO-AREQ2, DBISO-AREQ4.

One resolver (`ah_domain_types::state_layout`) computes every AH-written
location from three inputs: the channel, the checkout id and an environment
lookup. Every store, the sandbox's sensitive-path set
([`agent_harbor_state.rs`](../crates/ah-domain-types/src/agent_harbor_state.rs)),
the branch-view list of live state directories
([`ah_core::state_roots`](../crates/ah-core/src/state_roots.rs)) and the
daemon's runtime paths take their paths from it, so they cannot disagree.

The release column is the existing layout, so installed releases keep their
data. Each dev entry replaces the release entry's application directory name
(`agent-harbor`, `.agent-harbor`, `agentharbor`, `io.agentharbor`,
`AgentHarbor`, `ah`) with the same name plus `-dev`, and appends
`<checkout>`:

| Root                                             | Platform | `release`                                                         | `dev`                                                            |
| ------------------------------------------------ | -------- | ----------------------------------------------------------------- | ---------------------------------------------------------------- |
| state (`state.db`, `server.pid`)                 | Linux    | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/`                 | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor-dev/<checkout>/` |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`     |
|                                                  | Windows  | `%LOCALAPPDATA%\agent-harbor\`                                    | `%LOCALAPPDATA%\agent-harbor-dev\<checkout>\`                    |
| data (`daemon.sqlite`, recordings)               | Linux    | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor/`                  | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor-dev/<checkout>/`  |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`     |
|                                                  | Windows  | `%APPDATA%\agent-harbor\`                                         | `%APPDATA%\agent-harbor-dev\<checkout>\`                         |
| cache                                            | all      | the platform cache directory's `agent-harbor/`                    | its `agent-harbor-dev/<checkout>/`                               |
| managed agent homes                              | all      | `~/.agent-harbor/`                                                | `~/.agent-harbor-dev/<checkout>/`                                |
| control and ACP sockets                          | Linux    | `$XDG_RUNTIME_DIR/agentharbor/` (else the local data directory's) | `$XDG_RUNTIME_DIR/agentharbor-dev/<checkout>/`                   |
|                                                  | macOS    | `~/Library/Caches/io.agentharbor/`                                | `~/Library/Caches/io.agentharbor-dev/<checkout>/`                |
|                                                  | Windows  | `%LOCALAPPDATA%\AgentHarbor\`                                     | `%LOCALAPPDATA%\AgentHarbor-dev\<checkout>\`                     |
| task-manager socket                              | Linux    | `${XDG_RUNTIME_DIR:-/tmp}/ah/`                                    | `${XDG_RUNTIME_DIR:-/tmp}/ah-dev/<checkout>/`                    |
|                                                  | macOS    | `${TMPDIR:-/private/tmp}/ah/`                                     | `${TMPDIR:-/private/tmp}/ah-dev/<checkout>/`                     |
|                                                  | Windows  | pipe `\\.\pipe\agent-harbor-task-manager`                         | pipe `\\.\pipe\agent-harbor-task-manager-dev-<checkout>`         |
| long socket path fallback (Unix)                 | Linux    | `/tmp/io.agentharbor/`                                            | `/tmp/io.agentharbor-dev/<checkout>/`                            |
|                                                  | macOS    | `/tmp/io.agentharbor/`                                            | `/tmp/io.agentharbor-dev/<checkout>/`                            |
| REST port probe (`MAX_REST_PORT_ATTEMPTS` = 100) | all      | 3001 to 3100                                                      | 3101 to 3200                                                     |

Dev roots are siblings, not children, of the release roots: deleting
`agent-harbor-dev` never touches release state, and the release roots never
contain dev state. `quarantine/` sits beside the store it holds, and logs,
key files and the instance lock stay where they are today relative to their
store.

A CLI of one channel never connects to, stops or replaces a daemon of
another: the paths differ, and the handshake refuses a daemon whose channel or
checkout id differs from the client's, naming both. This closes the path by
which a launch command replaces a daemon of a different build with its own
(read from the code; not reproduced in the 2026-10-24 investigation).

Not channel-scoped: the user-authored configuration (`config.toml`, see
[Configuration.md](Configuration.md)), which AH does not migrate. The
credential store (`~/.config/agent-harbor/credentials` and its platform
variants) is decided in [Open questions](#open-questions).

### Explicit overrides

The existing path overrides keep their meaning and win over the channel's
defaults: `AH_HOME` and `AH_DAEMON_DB_PATH`
([State-Persistence.md](State-Persistence.md#db-locations)),
`AH_DAEMON_PID_FILE`, `AH_DAEMON_CONTROL_SOCK`, `AH_SOCKET_DIR`,
`AH_TASK_MANAGER_PIPE`, `AH_REST_PORT`, and the directory overrides listed in
`ah_core::state_roots::EXPLICIT_DIRECTORY_OVERRIDES` (`AH_CACHE_HOME`,
`AH_RECORDINGS_DIR` and the others). An override is a location, not an
opt-in: it never makes a dev build share release state. Ownership is decided
by the store's identity stamp, not by the path
([§ Store identity and classification](#store-identity-and-classification)).
A dev build whose override leads it to a release-owned store without
`AH_SHARE_RELEASE_STATE=1` does not open that store at all: it reports the
[override refusal](#messages) and runs with the store unavailable.

### Sharing release state from a dev build

Serves: DBISO-AREQ3.

`AH_SHARE_RELEASE_STATE=1` makes a dev build resolve the release column. It
is the only opt-in, and it is documented in
[CLI/state.md](CLI/state.md#environment). It is an environment variable on
purpose: when a launcher strips it, the build falls back to its own dev state,
which is the safe direction.

A store is **owned** by the channel its
[identity stamp](#store-identity-and-classification) names. A non-empty store
without a stamp (every database that exists today) is presumed owned by
`release`, except in a test process, where it is presumed owned by the
running build. A dev build therefore never stamps, migrates or repairs an
unstamped store it reaches through an override or through
`AH_SHARE_RELEASE_STATE`.

A build opening a store owned by another channel is **sharing** that store.
A dev build shares a release-owned store only under `AH_SHARE_RELEASE_STATE=1`
(otherwise it refuses to open it, [§ Explicit overrides](#explicit-overrides));
a release build that an override leads to a dev-owned store shares it. A
sharing build:

- opens the store read-write only when the store's history already contains
  every migration the build embeds (classification `current` or `ahead`);
- otherwise opens it read-only (degraded, [§ Degraded mode](#degraded-mode))
  and prints the [sharing refusal](#messages) naming each pending version;
- never applies a migration, repairs, quarantines or re-stamps the store.

## Store identity and classification

Serves: DBISO-AREQ5, DBISO-AREQ8, DBISO-AREQ6.

Each migrated SQLite store carries a one-row table, `ah_store_identity`,
written in the same transaction as its first migration:

| Column         | Meaning                                                 |
| -------------- | ------------------------------------------------------- |
| `store`        | `daemon` or `state`                                     |
| `channel`      | channel of the build that created it                    |
| `checkout`     | checkout id, or empty for `release`                     |
| `schema_epoch` | the [schema epoch](#schema-epochs) the store belongs to |
| `created_by`   | full version string of the creating build               |
| `created_at`   | RFC 3339 UTC                                            |

The runner also records, per applied migration, the full version string of
the build that applied it (`applied_by`, a new column of the tracking table
that the runner adds to an existing table when it first opens it). The column
is nullable, and the identity table is not one of any consumer's product
marker tables, so builds that predate this spec still open a stamped store:
their runner inserts into the tracking table with an explicit column list and
reads only `version, description, success, checksum`
([`runner.rs`](../crates/ah-db-migrations/src/runner.rs)).

On every open, under the store's migration lock (`.migrate.lock`, which
already serializes concurrent creation), the runner classifies the store
against the build's embedded set before applying anything:

| Class        | Condition                                                                                                                                                                   |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `empty`      | no tables, or only foreign consumers' tables (unchanged from today)                                                                                                         |
| `current`    | every recorded row is embedded with the same checksum, and nothing is pending                                                                                               |
| `behind`     | every recorded row is embedded with the same checksum, and some embedded migrations are pending                                                                             |
| `ahead`      | the stamp's channel and epoch equal the build's, every embedded migration is recorded with the same checksum, and the extra rows all have versions above the build's newest |
| `foreign`    | anything else with a tracking table: a missing, modified or back-dated row; a stamp of another channel or epoch; or no stamp with unknown rows                              |
| `unreadable` | not a SQLite database, fails `PRAGMA quick_check`, or the runner's own tables are malformed                                                                                 |
| `legacy`     | pre-genesis, as defined in [Database-Migrations.md § Legacy databases](../docs/Database-Migrations.md#legacy-databases) (unchanged)                                         |

The classification and the offending versions, each tagged `missing`,
`modified` or `back-dated` with its `applied_by` and `applied_at` when known,
are one value (`StoreClassification`) that the messages, the daemon's state
report and `ah health` all print from.

### Behaviour by class

| Class        | Owner build (channel matches, not sharing)                        | Sharing build                                 |
| ------------ | ----------------------------------------------------------------- | --------------------------------------------- |
| `empty`      | create, migrate, stamp                                            | do not create; store unavailable for this run |
| `current`    | open read-write                                                   | open read-write                               |
| `behind`     | apply pending migrations, open read-write                         | degraded, sharing refusal                     |
| `ahead`      | open read-write without applying anything; report "newer release" | open read-write                               |
| `foreign`    | [repair](#repair), then open the rebuilt store read-write         | degraded, sharing refusal                     |
| `unreadable` | [repair](#repair) (the import reads what it can)                  | degraded                                      |
| `legacy`     | move the files to `quarantine/` (no import), then recreate        | degraded                                      |

A `legacy` store is moved aside rather than deleted, unlike the deletion that
[Database-Migrations.md § Legacy databases](../docs/Database-Migrations.md#legacy-databases)
describes today: legacy detection is a heuristic over table names, and
DBISO-AREQ5 forbids destroying a database on a guess.

An unstamped store whose rows are all embedded (every release database that
exists today) is `current` or `behind` and is stamped `release` by the first
release build that opens it. An unstamped store with unknown rows is
`foreign`: without a stamp a newer release cannot be told apart from a dev
build, and the fleet's databases are of the second kind.

`ahead` is safe to write only because release migrations within an epoch are
backward compatible ([§ Migration discipline](#migration-discipline)). It is
what makes DBISO-AREQ8 hold for rollbacks.

### Builds that predate this spec

Binaries built before this spec is implemented resolve the release paths
whatever their channel, and refuse any unrecognized row. Nothing a new build
does can change them. Two consequences follow, and neither is hidden:

- An old development binary still in use (another worktree's `target/`, an
  agent running a stale build) keeps writing the release databases. Each time
  it does, the next release build classifies the store `foreign` and repairs
  it, so the release keeps working (DBISO-AREQ1) at the cost of one quarantine
  per incident. The repair message names the `applied_by` of the foreign rows
  when the writer recorded it; old builds do not, so it names the versions.
- Rolling back to a release that predates this spec, after a newer release
  applied a migration it does not embed, fails exactly as it does today.
  DBISO-AREQ8 holds between releases that implement this spec. Whether the
  first such release should also move to new file names, so that older
  releases keep their own files untouched, is
  [open question 4](#open-questions).

## Repair

Serves: DBISO-AREQ5, DBISO-AREQ12.

Repair turns a `foreign` or `unreadable` store into a usable one without
modifying the original. Any process of the owning channel that classifies a
store this way runs it, under the store's migration lock; other processes of
that build wait on the lock (bounded by the existing open timeout) and then
find a `current` store. `ah state repair` ([CLI/state.md](CLI/state.md)) runs
the same procedure on demand.

Every connection repair opens on an original sets
[`SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE`](https://www.sqlite.org/c3ref/c_dbconfig_defensive.html#sqlitedbconfignockptonclose)
before its first read. Without it, closing the last connection to a WAL
database checkpoints the `-wal` into the main file and deletes the `-wal` by
its original name, which would modify the quarantined original and could
delete the rebuilt store's `-wal`.

1. **Exclusive access.** Open the original without migrations, set
   `locking_mode=EXCLUSIVE` and take `BEGIN EXCLUSIVE`. If another process
   holds it (typically the other build that wrote it), do not wait: enter
   [degraded mode](#degraded-mode), report the holder when the PID file names
   it, and retry at the next open or daemon reconciliation tick.
2. **Consistent copy.** `VACUUM INTO` a staging file in the quarantine
   directory, which folds the `-wal` contents in, then run
   `PRAGMA integrity_check` on the copy. For `unreadable`, salvage into the
   staging file with the SQLite
   [recovery API](https://www.sqlite.org/recovery.html) instead, and record
   what it could not recover.
3. **Move the original aside, whole.** Still holding the exclusive lock, and
   without checkpointing (the original stays byte for byte as found), rename
   the main file and every sibling that exists (`-wal`, `-shm`, `-journal`)
   into `quarantine/<UTC yyyymmddThhmmssZ>-<file name>/`, with a
   `REASON.json` (the `StoreClassification`, the repairing build, the staging
   file's name). The siblings move together or the step rolls back; a main
   file is never moved without its `-wal`. On Windows, where SQLite's open
   handles forbid renaming, the connection is closed first (still without a
   checkpoint) and the renames run under the store's migration lock alone; a
   process that opened the file in between makes the rename fail, and repair
   falls back to degraded mode as in step 1.
4. **Rebuild.** Create a fresh store at a temporary name beside the original,
   migrate it to the build's head, stamp it.
5. **Import** from the staging copy ([§ Import](#import)).
6. **Swap.** Rename the rebuilt store to the original name. Release the lock.
7. **Report** once per repair on stderr of the process that did it, in the
   daemon log, and in `ah health` until the operator acknowledges it with
   `ah state repair --acknowledge`.

Release quarantines are never deleted by AH. Dev quarantines keep the newest
five per store (DBISO-AREQ13). `quarantine/` joins the sandbox's sensitive
directory names.

## Import

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ7.

Import copies the rows a build can interpret from a source database of any
lineage into a target store of the build's own schema. It is used by repair,
by epoch conversion and by `ah state import`.

- **The source is never opened in place.** It is copied, with its `-wal`
  under the matching name, into a staging directory, and the copy is opened.
  The `-shm` is not copied: it is only an index of the `-wal`, and SQLite
  rebuilds it from the `-wal` when it is absent
  ([WAL format](https://www.sqlite.org/walformat.html)). SQLite then replays
  the WAL into the copy, so data that exists only in the `-wal` is imported
  and the original files are untouched. A `-wal` that no longer sits beside
  the main file can be named explicitly (`--wal`). A source that another
  process still holds open is copied with the
  [online backup API](https://www.sqlite.org/backup.html) from a read-only
  connection opened with checkpoint-on-close disabled, so the copy is
  consistent and the source unchanged.
- **Each table has a declared import policy** (`ImportPolicy` beside each
  store's schema in `ah-local-db`): its merge key (primary or natural key),
  the foreign keys to remap when the key is a local integer id, and whether
  it is imported at all (`skip` with a reason, e.g. derived caches that are
  rebuilt). A test fails when a table in the embedded schema has no policy.
- **Columns are matched by name.** The importer reads `PRAGMA table_info` of
  the source and copies only columns that exist in both, with the target's
  defaults for the rest. A source table or column the target does not know is
  counted, not guessed at.
- **Merge rule:** a row whose key is absent from the target is inserted; on a
  key present in both, the target row is kept and the conflict is counted. A
  repeated import of the same source therefore changes nothing.
- **One transaction per table**, so a table that fails (a constraint the
  source rows violate) is rolled back and reported, and the others still land.
- **Result:** per table, rows read, inserted, kept on conflict, failed; plus
  the source tables and columns not imported. Repair and `ah state import`
  print it, and repair stores it in `REASON.json`.

## Degraded mode

Serves: DBISO-AREQ5, DBISO-AREQ7, DBISO-AREQ6.

A store is degraded when this process cannot use it read-write: repair could
not get exclusive access, the build is sharing and a migration is pending, or
repair itself failed. (A dev build that an override led to a release-owned
store without `AH_SHARE_RELEASE_STATE=1` does not open it at all; the store is
unavailable, as in the first row of [§ Behaviour by class](#behaviour-by-class)
for a sharing build.) Then:

- the process opens the original read-only (`mode=ro`) when it is readable, and
  serves reads through the import policies' column matching, so a read never
  touches a column the build does not know;
- writes to that store fail with `StoreError::Degraded { store, path, class }`,
  and callers that today swallow open failures (`LaunchAccountAffinity::open`,
  the session registration in launch paths) surface it instead;
- the **daemon still starts**: subsystems on a healthy store run normally; each
  subsystem on a degraded store reports itself unavailable in the daemon's
  state report rather than serving empty data;
- account selection reads the account-limits tables read-only when it can.
  When it cannot, a launch that chooses among several accounts prints the
  [blind-selection line](#messages) and records `limit_data_unavailable` in
  its selection reason. That reason value is new; the selection policy itself
  is unchanged and stays in
  [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy),
  whose zero-telemetry fallback is what runs.

## Schema epochs

Serves: DBISO-AREQ8.

A **schema epoch** is a run of migrations that are each backward compatible
with every earlier release of the same epoch. Epoch 1 is the current
migration set, stored in `daemon.sqlite` and `state.db`. A change that cannot
be backward compatible (dropping or renaming a table or column, changing a
type or a constraint on existing rows, rewriting the meaning of existing
data) starts epoch N+1:

- its migrations live in their own directory and begin with a genesis;
- its stores have their own file names, `daemon.e<N>.sqlite` and `state.e<N>.db`;
- the first open of an epoch-N store that does not exist imports from the
  newest lower-epoch file present ([§ Import](#import)) and leaves that file
  untouched.

Releases of the older epoch keep working on their own file. What a newer
epoch writes after the conversion is not visible to them. That is the price
of a breaking change, and it is paid only when one is made.

## Migration discipline

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ11, DBISO-AREQ8.

The rules and the checks that enforce them. The contributor procedure is in
[Database-Migrations.md](../docs/Database-Migrations.md).

1. **Frozen on landing.** A migration file reachable from `agents`, `dev`,
   `stable` or a release tag never changes version, name or normalized SQL,
   and is never deleted. There is no skip: the commit-time hook keeps
   honouring `SKIP` for local work, but the range check below does not read
   it. Before landing, a branch may renumber its own unlanded migrations. The
   databases that can have applied them are dev-channel stores and the
   release stores of anyone who installed a package of that branch; both
   classify them `foreign` afterwards and are repaired.
2. **Landing order is version order.** Every migration a change adds must have
   a version above every migration version on the target ref's tip at the
   time of the check, and no version may repeat across migration roots that
   share a store. Rationale for choosing a land-time check over a runner that
   tolerates out-of-order migrations: a tolerant runner applies the same set
   in different orders on different machines, so the resulting schema depends
   on history and correctness depends on every pair of migrations commuting,
   which no check can establish for data migrations. A land-time check keeps
   "the schema is a function of the version set" true and costs a rename
   before landing.
3. **The one escape hatch.** If a back-dated migration reaches `agents` anyway
   (a bypassed hook), it cannot be renumbered (rule 1). It is listed in
   `crates/ah-local-db/migrations/out-of-order.allow` by a reviewed commit, and
   the runner applies a listed version even below the recorded maximum (and
   the pin test accepts it in the tree). The CI job accepts a listing only
   when applying the set in version order and in landing order yields
   identical normalized catalogs. No other version is ever applied out of
   order. The file starts with every back-dated migration already on
   `agents` (among them `20260929000001` and `20261022000200`, which make 277
   ancestors of the 2026-10-24 fleet pin produce databases the pin refuses);
   DBISO-M5 derives the complete list from `agents` history.
4. **Backward compatible within an epoch.** A migration that lands on `agents`
   may only add tables, add columns that are nullable or have a default, add
   indexes on new tables or non-unique indexes on existing ones, add views and
   triggers that do not reject writes valid under the previous schema, and
   insert seed rows. Anything else starts a new epoch. The check is a
   statement allow-list over the normalized SQL, run by the range check; a
   trigger body containing `RAISE` is outside the list.
5. **Exact embedding.** `ah-local-db` (and every other crate that embeds
   migrations with `sqlx::migrate!`) has a `build.rs` that emits
   `cargo:rerun-if-changed=<migration root>` for each root (cargo rescans a
   directory for any change, additions included) and compiles in a SHA-384
   digest of the sorted `(path, normalized checksum)` list. `ah health` prints
   the head version and digest; a test compares the digest with the tree.
6. **Release builds come from committed trees.** The `release` channel is
   only set by packaging of a committed tree (see
   [§ Build channels](#build-channels)), so no uncommitted migration can reach
   release state.

### The range check

`scripts/hooks/check-migrations-append-only.py --range <base>..<head> --target
<ref>` compares trees, not a staged diff:

- `<base>` is the merge base of `<head>` with the target ref's tip; files
  present at `<base>` must be byte-identical in normalized SQL at `<head>`
  (rule 1), and so must their lines in the checksum manifest — recomputing
  the manifest in the same commit does not help;
- added files are checked against the target tip's maximum version, for
  duplicates, for the epoch rule and against `out-of-order.allow` (rules 2-4);
- the check runs on the merged tree, so a merge commit that only combines two
  already-checked parents is evaluated on what it produces, without the
  false positive of a per-commit diff.

It runs in four places, and CI calls the script directly, not through
`prek`, so `SKIP` cannot disable it. CI checks out with full history
(`fetch-depth: 0`) so that the merge base and the target tip exist:

| Where                                         | Range                                                                                                                                     |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `pre-push` hook                               | each pushed commit against a freshly fetched `origin/agents`; blocking for pushes to an integration ref, rule 2 only warns for other refs |
| CI, every push and PR                         | `merge-base(origin/agents, HEAD)..HEAD`, target `origin/agents`                                                                           |
| CI, push to `agents`                          | the push's `before..after`, target `before`; a failure blocks promotion                                                                   |
| Promotion to `dev`, `stable`, release tagging | the promotion range; required, blocking                                                                                                   |

Pushes to `agents` are direct, so the `pre-push` hook is the only check that
runs before a change lands, and `--no-verify` or `SKIP` bypass it. The CI job
on `agents` catches what it missed after landing, and rule 3 then applies;
the promotion gate keeps it from reaching `dev`, `stable` or a tag. Whether
to also block such pushes on the server is
[open question 6](#open-questions).

The single-tree pin test (`crates/ah-local-db/tests/migration_policy.rs`)
stays as it is; it proves the tree is self-consistent, which the range check
assumes.

## Messages

Serves: DBISO-AREQ6, DBISO-AREQ7, DBISO-AREQ3.

The wording below is normative up to the values. `<store>` is `daemon
database` or `state database`.

Repair, printed once by the process that did it:

```text
ah: the daemon database ~/.local/share/agent-harbor/daemon.sqlite was written by another build:
ah:   missing from this build: 20261024000100 (applied 2026-10-24T07:12:03Z by 0.7.2-dev+5296e9b57.agents)
ah:   modified: 20261021000001
ah:   back-dated: 20261017000200, 20261018000001
ah: kept the original in ~/.local/share/agent-harbor/quarantine/20261024T081500Z-daemon.sqlite/
ah: rebuilt it and imported 1243 of 1243 sessions, 88 of 88 account-limit windows; 2 tables not imported (see `ah health`)
```

Degraded, printed once per process:

```text
ah: the state database ~/.local/state/agent-harbor/state.db is read-only for this run: another process holds it (pid 4242), so it could not be repaired; see `ah health`
```

Sharing refusal:

```text
ah: this dev build is using release state (AH_SHARE_RELEASE_STATE=1) and would have to migrate the daemon database ~/.local/share/agent-harbor/daemon.sqlite:
ah:   pending in this build: 20261024000200
ah: release state is never migrated by another channel; it is read-only for this run
```

Override refusal (dev build, release-owned store, no opt-in):

```text
ah: AH_DAEMON_DB_PATH points this dev build at ~/.local/share/agent-harbor/daemon.sqlite, which the release channel owns; not opening it. Set AH_SHARE_RELEASE_STATE=1 to share it, or point AH_DAEMON_DB_PATH elsewhere
```

Blind account selection:

```text
ah: chose account <alias> without account-limit data (daemon database degraded: foreign); it may be at a limit
```

## `ah health`

Serves: DBISO-AREQ6, DBISO-AREQ11.

`ah health` classifies each store from a read-only connection and never
creates, migrates, repairs or stamps one. A **Local state** section, one
entry per store, plus the build:

- build channel, checkout id (dev), embedded head version and set digest per
  migration root;
- per store: path, identity stamp, class, offending versions, mode
  (`read-write`, `read-only (degraded)`, `shared`, `unavailable`), and for `ahead` the newest
  `applied_by`;
- unacknowledged repairs: quarantine directory and the import result;
- status: `ok` for `current`/`ahead`, `warn` for an unacknowledged repair or
  sharing, `error` for degraded or unavailable. The suggested action names the exact command
  (`ah state repair --store daemon`, `ah state import <path>`).

`ah health --json` carries the same as `local_state.build` and
`local_state.stores[]` with the field names above in snake case. The terminal
formatting is in [CLI/state.md](CLI/state.md#ah-health-local-state).

## Open questions

1. **Decision Needed: the credential store.** The credential vault under
   `~/.config/agent-harbor/credentials` is written by AH. Channel-scoping it
   follows DBISO-AREQ2, but leaves dev builds without logins. Proposed: scope
   it per channel and let a dev build read (never write) the release vault
   when `AH_SHARE_RELEASE_STATE=1` is set.
2. **Decision Needed: what "shared ref" means for renumbering.** Rule 1 freezes
   migrations on integration refs and release tags, and allows renumbering an
   unlanded migration on a pushed feature branch. Freezing them on every
   remote ref would make rule 2 unsatisfiable for a branch that was pushed
   before another branch landed a higher version. Proposed: integration refs
   and tags, as written.
3. **Decision Needed: automatic repair.** Release builds repair a `foreign`
   store automatically, because waiting for the operator leaves the daemon
   degraded. An operator who prefers to be asked would need a configuration
   switch; none is proposed.
4. **Decision Needed: a file-name break at the first release that implements
   this spec.** Releases that predate this spec refuse any store a newer
   release migrated, and old development binaries keep writing the release
   paths ([§ Builds that predate this spec](#builds-that-predate-this-spec)).
   If the first implementing release opened its stores as epoch 2
   (`daemon.e2.sqlite`, `state.e2.db`, imported once from the current files),
   rollbacks to older releases would find their own files untouched, and old
   development binaries would stop reaching the files new releases use. The
   cost is that sessions written by an older release after the switch are
   not visible to the newer one. Proposed: adopt it.
5. **Decision Needed: release channel for packages of unlanded commits.** The
   Nix derivation marks any committed tree `release`, including a feature
   branch whose migrations may still be renumbered (rule 1). Repair keeps
   such machines working, at the cost of a quarantine. Restricting the
   channel to commits reachable from an integration ref or tag cannot be
   decided inside the Nix build. Proposed: accept, as written.
6. **Decision Needed: a server-side gate for migration changes.** A GitHub
   push ruleset restricting the migration roots on `agents` would force
   migration changes through a pull request with the range check required,
   making DBISO-AREQ10's "before it lands" hold even when the local hook is
   bypassed. Proposed: defer until the first post-landing failure of the CI
   job.

## Implementation

Planned entry points (none exist yet):

- Channel and checkout id: `crates/ah-domain-types/build.rs`, `BUILD_CHANNEL`.
- One resolver: `ah_domain_types::state_layout`, behind the resolvers that
  exist today: `ah_domain_types::ah_state_base_dir`,
  `Database::default_daemon_path` and `daemon_data_dir` in
  [`connection.rs`](../crates/ah-local-db/src/connection.rs), the PID file and
  control socket in [`ah-server/src/paths.rs`](../crates/ah-server/src/paths.rs),
  `socket_dir` and `task_manager_socket_path` in
  [`task_manager_wire.rs`](../crates/ah-core/src/task_manager_wire.rs),
  `default_uds_path` in [`ah-acp-bridge`](../crates/ah-acp-bridge/src/lib.rs),
  `ah_managed_state_root` in
  [`agent/start.rs`](../crates/ah-cli/src/agent/start.rs),
  `DEFAULT_REST_PORT` in
  [`daemon/serve.rs`](../crates/ah-cli/src/daemon/serve.rs), and the two
  enumerations
  [`agent_harbor_state.rs`](../crates/ah-domain-types/src/agent_harbor_state.rs)
  and [`ah_core::state_roots`](../crates/ah-core/src/state_roots.rs).
- Classification, stamp, `applied_by`: `crates/ah-db-migrations`
  (`plan.rs`, `runner.rs`).
- Repair and import: `crates/ah-local-db/src/state_repair.rs`,
  `ImportPolicy` beside each store's schema.
- Range check: `scripts/hooks/check-migrations-append-only.py --range`,
  `.github/workflows/ci.yml`, the `pre-push` stage in `.pre-commit-config.yaml`.

## Key Integration Tests

Planned; listed with their milestones in the milestone file (DBISO-M8 holds
the end-to-end set).
