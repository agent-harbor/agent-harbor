---
title: Local State Isolation and Coexistence
status: Draft
last_updated: 2026-10-25
---

# Local State Isolation and Coexistence

> **Status:** ☐ Planned. Milestones DBISO-M1 to DBISO-M9 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> DBISO-AREQ1, DBISO-AREQ9 and DBISO-AREQ14 are the operator's requirements.
> The other areqs are `[status:proposed]` until the operator confirms them.
> Store creation, the rollout import, repair and import are in
> [Local-State-Recovery.md](Local-State-Recovery.md); the migration rules and
> promotion gates in [Database-Promotion-Gates.md](Database-Promotion-Gates.md). The code this
> spec builds on was read on `agents` @ `5296e9b57` on 2026-10-24; branch and
> tag facts were checked on 2026-10-25.

## Overview

Every Agent Harbor (AH) build on a machine writes local state: the daemon
database, the CLI state database, key files, recordings, the daemon's PID file
and sockets. Each database carries a migration history that the shared runner
checks on every open ([Database-Migrations.md](../docs/Database-Migrations.md)).
The runner refuses a history it does not recognize, and that refusal is
correct: the alternative is running code against a schema it was not written
for.

The refusal becomes an outage when one build writes another build's files. A
development build, a test, or a build of an `agents` commit can each record
migrations that a release does not embed, and from then on the release cannot
open its own state
([issue](../issues/2026-10-24-account-selection-runs-blind-when-the-daemon-database-cannot-be-opened.org)).

This spec makes that outcome impossible for a released build:

1. **Channels with their own state.** Each build has a _build channel_, fixed
   when it is built: `release` (a commit on `dev` or `stable`), `integration`
   (a packaged commit that is not known to be on `dev`, such as the `agents`
   commits fleets pin today) or `dev` (everything else). Each channel has
   exactly one location per database, and no build uses another channel's
   locations unless the operator asks.
2. **New file names.** Databases of builds that implement this spec have new
   file names, so builds that predate it, which keep writing today's files,
   never reach them. The first run imports today's files by copy and leaves
   them untouched.
3. **Loud refusal, explicit repair.** A build that finds a history it does not
   recognize in its own database writes nothing to it, uses no other database
   in its place, and says so on every command. The operator repairs it with
   one command that keeps the original and carries over the readable data.
4. **Migration discipline at `dev`.** Migrations may be rewritten on `agents`
   and branches; from `dev` on they are frozen. Promotion to `dev` is gated by
   tree checks and by upgrade and rollback tests against populated databases of
   earlier releases ([Database-Promotion-Gates.md](Database-Promotion-Gates.md)).

## Authoritative Requirements

### DBISO-AREQ1: A released build always opens its own state, whatever else ran on the machine

Operator requirement (2026-10-24), verbatim: "We need to find a solution that
would ensure that this never happens again in real releases of the product."

Stated as an outcome: a released build of AH is never left unable to open its
own local state because another build (a development, test, CI or integration
build, or an older or newer release) used the same machine. A "released build"
is a `release`-channel build ([§ Build channels](#build-channels)): one built
from a commit on `dev` or `stable`, release tags included. Packages of
`agents` commits, which fleets pin today, are `integration` builds and are not
released builds; what they are promised is DBISO-AREQ13. Rationale: the
installed release is what operators depend on; a developer trying a fix, a
test run, an integration pin or a rollback must not take it down. Observed:
the end-to-end tests in DBISO-M9 run each kind of other build against the same
user account as a release build, and the release build's daemon starts and
serves its sessions afterwards in every case.

### DBISO-AREQ9: A migration that reached `dev` is never rewritten

Operator requirement (2026-10-25), verbatim: "I think we can allow rewriting
migrations in agents, but if something reaches dev, it should not be
rewritten."

Stated as an outcome (wording pending operator confirmation): once a migration
file is in a commit on `dev` (and therefore in what reaches `stable` and
release tags), its version, file name and normalized SQL never change and it
is never deleted. On `agents` and on other branches a migration may be
renumbered, edited, squashed or deleted until it reaches `dev`. Rationale:
release builds come only from `dev` and `stable`, so freezing there protects
every release database while leaving high-churn integration free to fix its
migrations. Observed: the promotion gate refuses a pull request into `dev`
that renames, renumbers, deletes or non-comment-edits a migration present at
`dev`'s tip, and no `SKIP` disables it (DBISO-M5).

### DBISO-AREQ14: Promotion to `dev` proves upgrade and rollback from populated databases of earlier releases

Operator requirement (2026-10-25), verbatim: "Since dev have hard gates while
agents should have minimal gates, the dev gates must also include realistic
upgrade and rollback tests from populated databases from previous versions."

Stated as an outcome (wording pending operator confirmation): a change reaches
`dev` only after the release it would become has opened populated databases
written by earlier releases, migrated them, and served all their data through
the product's own read paths, and after the earlier releases have opened and
used the databases it migrated. Rationale: "the migrations apply" does not
show that data survives, nor that a rollback works; only real databases of
real earlier releases show both. Observed: the promotion gate's fixture upgrade
and rollback tests ([Database-Promotion-Gates.md § Fixture tests](Database-Promotion-Gates.md#fixture-tests))
fail on a seeded data-losing migration and on a seeded backward-incompatible
migration, and fail closed when the fixture corpus is missing.

## Proposed requirements `[status:proposed]`

These are the planning agent's decomposition of DBISO-AREQ1, DBISO-AREQ9 and
DBISO-AREQ14, written from the root-cause investigation of 2026-10-24 and the
operator's review of 2026-10-25. They become authoritative requirements once
the operator confirms them.

### DBISO-AREQ2: No build uses another channel's state by default

A build reads and writes none of another channel's state (any database, key
file, recording, log, PID file, socket or lock) unless the operator explicitly
asks it to. This holds whatever the working directory, and when the launching
process strips AH's environment variables (as `ah agent start` does for the
agents it launches). Rationale: every lockout observed so far began with a
non-release build opening the default paths. Observed: a dev build and an
integration build, each run from a directory outside any checkout with
`AH_HOME` and `AH_DAEMON_DB_PATH` unset, leave every file under the release
roots byte-identical (DBISO-M9).

### DBISO-AREQ3: Sharing release state from a non-release build is explicit and cannot change the release schema

The operator can tell a dev or integration build to use the release state (to
test a fix against real data). The opt-in is a single documented switch;
pointing a path override such as `AH_HOME` at release state is not an opt-in.
While sharing, the build applies no migration to, repairs nothing in, and
re-stamps nothing in the release databases. Rationale: sharing is sometimes
necessary, but it must not be able to recreate the lockout. Observed: a dev
build with an unreleased migration, run with the opt-in, does not open the
release daemon database, names the pending version, and the release build
opens the database unchanged afterwards.

### DBISO-AREQ4: Tests never fall back to a real home directory (non-negotiable constraint)

A test process that has not been given an explicit state location fails
loudly instead of resolving any default under the real home directory, for
every channel. Rationale: a test that opened the default daemon database
(fixed in `cf041c4e6`) is one of the recorded writers. Labelled a
non-negotiable constraint because the means (refuse, never default) is the
requirement. Observed: a test that clears its explicit root and opens the
default store gets a typed error, and no file appears under the real home.

### DBISO-AREQ5: A build never silently uses a different database, and never writes one whose history it does not recognize

Each database a build uses has exactly one location: the one its channel
defines, or the one an explicit override names. The build never puts another
database in its place: not a rebuilt one, not one at another path, not one of
another channel. Filling a store that does not exist yet from older files at
the same root (the first-run import of DBISO-AREQ15) is not a substitute: the
result is the store at its one location, the source files are not modified,
and the build says what it imported. A history is **recognized** when it is
the build's embedded migration set or a prefix of it, or, for a store of the
build's own channel and epoch, that set followed only by newer versions. When
the database at the location carries any other history, the build leaves it
byte for byte as found, does not migrate it, and does not use it. It reports
the problem on every command, the daemon starts with that database marked
unavailable, and every feature that needs it fails with an error. No build
repairs, rebuilds, moves or deletes a database by itself: the database is put
right only by an explicit operator command, which keeps the original byte for
byte in a quarantine directory beside the store and carries over every row
the build can read. Rationale: a release that quietly moved to another
database would hide data from the operator and diverge from what earlier
releases see; one that wrote an unknown schema could corrupt it. Observed:
DBISO-M9's foreign-lineage test seeds the release
databases with another lineage's migrations and sessions; every `ah` command
prints the refusal naming the store, path, versions and repair command, the
files are unchanged, and after `ah state repair` the daemon lists the imported
sessions and the original is in quarantine unchanged.

### DBISO-AREQ6: Every state problem names the store, the file, the versions and the fix

Any message about a database that is unavailable, was refused, was imported or
was repaired names the store (`daemon` or `state`), its absolute path, for a
migration mismatch each offending version with its kind, and the exact command
that resolves it. `ah health` reports the same for every store. Rationale: two
fleet incidents were diagnosed by guessing which of two databases had failed.
Observed: tests match the exact message lines in [§ Messages](#messages) and
the `ah health` JSON fields.

### DBISO-AREQ7: An unusable daemon database never leads to blind account selection

When the daemon database is unavailable, a launch that would choose among
several stored accounts does not choose: it fails with an error that names the
database and the repair command, and says how to name an account explicitly.
A launch that names its account proceeds. Rationale: the 2026-10-24 fleet
matrix picked an account at its weekly limit because a database failure
removed all limit data without a word. Observed: with the daemon database
refused, a host-home launch over two stored accounts exits non-zero with that
error and starts no agent; the same launch with an explicit account starts.

### DBISO-AREQ8: Releases roll back and forward on one machine

Rolling back to an earlier release that implements this spec, or running two
such releases side by side (a second install on `PATH`, a lagging executor
image, a Nix generation rollback), leaves both able to open their state, and
each sees the data the other wrote that its schema can represent. Across a
[schema epoch](#schema-epochs) boundary, the older release keeps its own file
untouched. Rationale: the 2026-10-12 lockout was a newer build locking out an
installed release. Observed: DBISO-M8's fixture rollback test, which is part of
every promotion to `dev` (DBISO-AREQ14), and DBISO-M9's end-to-end test.

### DBISO-AREQ10: No migration ordering accident reaches `dev`

A change whose migrations would make a database created by one `dev` commit
unopenable by another (a version at or below one already on `dev`, a
duplicate version, a version collision between roots that share a store) is
refused before it reaches `dev`. Rationale: 277 ancestors of the 2026-10-24
pin produce fresh databases the pin refuses; on `agents` such accidents are
repairable by renumbering (DBISO-AREQ9), on `dev` they are not. Observed: a
pull request into `dev` that adds a back-dated migration fails the required
promotion gate.

### DBISO-AREQ11: A build embeds exactly the migration files in its source tree

A build's embedded migration set equals the set of migration files in the tree
it was built from, including files added since the previous incremental build,
and a build of a working tree with uncommitted changes is a `dev` build.
Rationale: stale embedded sets and never-committed working-tree migrations
were both observed in the investigation. Observed: adding a migration file and
rebuilding without touching any Rust source changes the embedded set digest
that `ah health` reports.

### DBISO-AREQ12: Machines already affected get their session history back

A machine whose current databases carry another lineage's migrations, or whose
operator moved a database aside by hand, reaches a working release with its
session history. A moved-aside database is importable, including the data
still in its `-wal` sibling. Rationale: fleet hosts are in this state today.
Observed: DBISO-M9's rollout test imports a legacy database with dev-lineage
migrations, and its recovery test imports a moved-aside database whose newest
sessions exist only in its `-wal` file; those sessions are listed afterwards.

### DBISO-AREQ13: Non-goal: compatibility guarantees for integration and development state

Integration-channel and dev-channel state carry no forward or backward
compatibility guarantee: a migration rewritten on `agents` or on a branch can
leave such a database with a history the next build does not recognize. What
AH does promise for these channels is detection, the loud refusal of
DBISO-AREQ5 and the explicit repair that imports the readable data, so session
history survives a rewrite. Dev-channel quarantines are bounded in number.
Rationale: DBISO-AREQ9 lets `agents` rewrite migrations; promising
compatibility to builds of `agents` would take that back. Observed: DBISO-M9's
integration rewrite test, and the dev quarantine bound test (DBISO-M4).

### DBISO-AREQ15: Upgrading to the first release with channel isolation keeps history and leaves earlier files untouched

The first release that implements this spec starts with the data of the
databases that earlier builds left at today's locations, and it never modifies
those files. A rollback to a release that predates this spec therefore finds
its own files as it left them (without what the newer release wrote since).
Rationale: the operator accepted a new database path if it simplifies the
rollout (2026-10-25); the outcome it buys is that no pre-spec build can lock
out a new release and no new release can lock out a pre-spec one. Observed:
DBISO-M9's rollout test.

## Build channels

Serves: DBISO-AREQ1, DBISO-AREQ2, DBISO-AREQ11, DBISO-AREQ13.

A **build channel** is a compile-time constant of every AH binary
(`ah_domain_types::BUILD_CHANNEL`), set from the build-time variable
`AH_BUILD_CHANNEL` by the `ah-domain-types` build script. It is never read
from the environment, the working directory or the git state at run time.

| Channel       | Which builds                                                                                                                                                                | How it is set                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `release`     | Builds of a commit on `dev` or `stable`, release tags included: the release workflow's installers and archives, and the Nix output `packages.<system>.ah-release`           | `.github/workflows/release.yml` first checks, with full history, that the commit is an ancestor of `origin/dev` or `origin/stable` and that the checkout is clean; only then do its build jobs run with `AH_BUILD_CHANNEL=release` in their environment, whether they build with `just build-*` (Cargo; the Linux portable binaries, the Electron apps, the Windows and macOS builds) or through Nix. A dispatched dry run of a commit that fails the check builds `integration` artifacts. `publish-release.yml`, which publishes an earlier run's artifacts, checks the ancestry of that run's commit before publishing anything. The `ah-release` derivation sets `AH_BUILD_CHANNEL=release` and refuses to evaluate for a dirty tree (`self.dirtyRev`) |
| `integration` | Packaged builds of a committed tree that is not established to be on `dev`: the default Nix outputs (`packages.<system>.ah` and the outputs built from it) of a clean flake | The default derivations set `AH_BUILD_CHANNEL=integration` when the flake has a `rev`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `dev`         | Every other build: `cargo build`, `just`, IDE builds, CI test builds, test binaries, and a Nix build of a dirty tree                                                        | Default when `AH_BUILD_CHANNEL` is unset; the default derivations set `dev` when the flake has no `rev`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

The build script fails on any other value and emits
`cargo:rerun-if-env-changed=AH_BUILD_CHANNEL`, so an incremental build never
keeps a stale channel. The defaults all lean the safe way: a mis-packaged
build without the variable is `dev` and starts on empty dev state, and a Nix
user who does not choose `ah-release` gets `integration`.

A Nix build cannot see git history, so the `ah-release` derivation cannot
check that its revision is on `dev` or `stable`; selecting `ah-release` is the
pinner's statement that it is. The release workflows check it. The one other
release-channel build of a commit not yet on `dev` is the promotion gate's
candidate build, which is never published
([Database-Promotion-Gates.md § Fixture tests](Database-Promotion-Gates.md#fixture-tests)).
See [open question 5](#open-questions).

The channel is part of the version string, as a field after the build date
(`0.7.2-dev+5296e9b57.agents (release, 2026-10-24, channel integration)`; the
first slot stays the Cargo profile, see
[Versioning-Strategy.md](Versioning-Strategy.md#version-string-formats)), of
the daemon's PID file and of the daemon handshake. The `release` channel is
not the "release build" of
[Versioning-Strategy.md § Build Identification](Versioning-Strategy.md#build-identification)
(a clean tree at an exact `vX.Y.Z` tag): every packaged commit on `dev` is
`release`-channel, tagged or not.

A dev build also carries a **checkout id**, fixed at build time: the first 12
hex digits of the SHA-256 of the canonical absolute path of the Cargo
workspace root it was built from (for a dirty Nix build, of `self.dirtyRev`).
Two worktrees therefore never share dev state, and one worktree keeps its dev
state across rebuilds and branch switches. Integration builds have no checkout
id: integration builds of successive commits share one state, so a fleet that
moves its pin keeps its sessions.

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

Test processes are not a build channel; they are builds running under a
harness. A process is a **test process** when `AH_TEST_ISOLATION=1` or
`NEXTEST_RUN_ID` is set in its environment. cargo-nextest, which runs every
test in this workspace, sets `NEXTEST_RUN_ID` in each test process, so unit
tests, integration tests and the binaries they spawn all inherit it; the
`just test-*` recipes, the e2e harnesses and the fixture tests export
`AH_TEST_ISOLATION=1` for runners that are not nextest. Neither variable is
set through `.cargo/config.toml` `[env]`, because Cargo applies that table to
`cargo run` as well, which would make a developer's `cargo run -p ah-cli` a
test process. `ah agent start` does not strip either variable (neither is in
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
allow-list), the process is an ordinary build of its channel: it resolves its
channel's roots under whatever `HOME` it sees, and a dev or integration build
still never reaches release state, because the channel is compiled in.

## State roots

Serves: DBISO-AREQ2, DBISO-AREQ4, DBISO-AREQ5, DBISO-AREQ15.

One resolver (`ah_domain_types::state_layout`) computes every AH-written
location from three inputs: the channel, the checkout id and an environment
lookup. Every store, the sandbox's sensitive-path set
([`agent_harbor_state.rs`](../crates/ah-domain-types/src/agent_harbor_state.rs)),
the branch-view list of live state directories
([`ah_core::state_roots`](../crates/ah-core/src/state_roots.rs)) and the
daemon's runtime paths take their paths from it, so they cannot disagree.

The release column is the existing directory layout, so recordings, key files
and logs stay where they are. The integration column replaces the application
directory name (`agent-harbor`, `.agent-harbor`, `agentharbor`,
`io.agentharbor`, `AgentHarbor`, `ah`) with the same name plus
`-integration`; the dev column with the same name plus `-dev`, followed by
`<checkout>`:

| Root                                             | Platform | `release`                                                         | `integration`                                                 | `dev`                                                            |
| ------------------------------------------------ | -------- | ----------------------------------------------------------------- | ------------------------------------------------------------- | ---------------------------------------------------------------- |
| state (state database, `server.pid`)             | Linux    | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/`                 | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor-integration/` | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor-dev/<checkout>/` |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-integration/`     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`     |
|                                                  | Windows  | `%LOCALAPPDATA%\agent-harbor\`                                    | `%LOCALAPPDATA%\agent-harbor-integration\`                    | `%LOCALAPPDATA%\agent-harbor-dev\<checkout>\`                    |
| data (daemon database, recordings)               | Linux    | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor/`                  | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor-integration/`  | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor-dev/<checkout>/`  |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-integration/`     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`     |
|                                                  | Windows  | `%APPDATA%\agent-harbor\`                                         | `%APPDATA%\agent-harbor-integration\`                         | `%APPDATA%\agent-harbor-dev\<checkout>\`                         |
| cache                                            | all      | the platform cache directory's `agent-harbor/`                    | its `agent-harbor-integration/`                               | its `agent-harbor-dev/<checkout>/`                               |
| managed agent homes                              | all      | `~/.agent-harbor/`                                                | `~/.agent-harbor-integration/`                                | `~/.agent-harbor-dev/<checkout>/`                                |
| control and ACP sockets                          | Linux    | `$XDG_RUNTIME_DIR/agentharbor/` (else the local data directory's) | `$XDG_RUNTIME_DIR/agentharbor-integration/`                   | `$XDG_RUNTIME_DIR/agentharbor-dev/<checkout>/`                   |
|                                                  | macOS    | `~/Library/Caches/io.agentharbor/`                                | `~/Library/Caches/io.agentharbor-integration/`                | `~/Library/Caches/io.agentharbor-dev/<checkout>/`                |
|                                                  | Windows  | `%LOCALAPPDATA%\AgentHarbor\`                                     | `%LOCALAPPDATA%\AgentHarbor-integration\`                     | `%LOCALAPPDATA%\AgentHarbor-dev\<checkout>\`                     |
| task-manager socket                              | Linux    | `${XDG_RUNTIME_DIR:-/tmp}/ah/`                                    | `${XDG_RUNTIME_DIR:-/tmp}/ah-integration/`                    | `${XDG_RUNTIME_DIR:-/tmp}/ah-dev/<checkout>/`                    |
|                                                  | macOS    | `${TMPDIR:-/private/tmp}/ah/`                                     | `${TMPDIR:-/private/tmp}/ah-integration/`                     | `${TMPDIR:-/private/tmp}/ah-dev/<checkout>/`                     |
|                                                  | Windows  | pipe `\\.\pipe\agent-harbor-task-manager`                         | pipe `\\.\pipe\agent-harbor-task-manager-integration`         | pipe `\\.\pipe\agent-harbor-task-manager-dev-<checkout>`         |
| long socket path fallback (Unix)                 | all      | `/tmp/io.agentharbor/`                                            | `/tmp/io.agentharbor-integration/`                            | `/tmp/io.agentharbor-dev/<checkout>/`                            |
| REST port probe (`MAX_REST_PORT_ATTEMPTS` = 100) | all      | 3001 to 3100                                                      | 3101 to 3200                                                  | 3201 to 3300                                                     |

Other channels' roots are siblings, not children, of the release roots:
deleting `agent-harbor-dev` or `agent-harbor-integration` never touches release
state, and the release roots never contain another channel's state.

### Database files

Every channel names its databases after the [schema epoch](#schema-epochs)
they belong to. Builds that implement this spec are epoch 2:

| Store           | File in its channel's root (or in `$AH_HOME`) | Legacy file (epoch 1): release roots, or `$AH_HOME` |
| --------------- | --------------------------------------------- | --------------------------------------------------- |
| daemon database | `daemon.e2.sqlite` (data)                     | `daemon.sqlite` (data)                              |
| state database  | `state.e2.db` (state)                         | `state.db` (state)                                  |

Each database has one location per channel: the file in the table, or the
location an [explicit override](#explicit-overrides) names. A build never
creates, opens for use, or falls back to any other file for that store. The
**legacy files** are the files every build that predates this spec uses, in
every channel (they all resolve the release roots, or `$AH_HOME` when it is
set); they belong to no channel of this spec. A build that implements this
spec never writes them, and opens them only as the read-only source of an
[import](Local-State-Recovery.md#import) ([§ Rollout](Local-State-Recovery.md#rollout-the-first-release-with-channel-isolation)).
Under `AH_HOME` the legacy files are `$AH_HOME/daemon.sqlite` and
`$AH_HOME/state.db`, and every channel imports from them, because the operator
chose that directory. `AH_DAEMON_DB_PATH` names one exact file and has no
legacy file: a file there that a pre-spec build wrote is `unstamped`
([§ Classes](#classes)) and is refused loudly.

`quarantine/` sits beside the store it holds (the repair procedure is in
[§ Repair](Local-State-Recovery.md#repair)):

| Store           | Linux (release)                                              | macOS (release)                                          | Windows (release)                         |
| --------------- | ------------------------------------------------------------ | -------------------------------------------------------- | ----------------------------------------- |
| daemon database | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor/quarantine/`  | `~/Library/Application Support/agent-harbor/quarantine/` | `%APPDATA%\agent-harbor\quarantine\`      |
| state database  | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/quarantine/` | `~/Library/Application Support/agent-harbor/quarantine/` | `%LOCALAPPDATA%\agent-harbor\quarantine\` |

The other channels' quarantines sit at the same place in their roots; under
`AH_HOME` it is `$AH_HOME/quarantine/`, and beside the file for
`AH_DAEMON_DB_PATH`. `quarantine/` joins the sandbox's sensitive directory
names. Logs, key files and the instance lock stay where they are today
relative to their store.

### Runtime endpoints and the handshake

A CLI never connects to, stops or replaces a daemon of another channel: the
paths differ, and the handshake carries the channel, the checkout id and the
schema epoch, and refuses a daemon whose values differ from the client's,
naming both. This closes the path by which a launch command replaces a daemon
of a different build with its own (read from the code; not reproduced in the
2026-10-24 investigation).

A daemon that answers on the release endpoints without these fields predates
this spec and serves the legacy files. A release CLI never uses it: it stops
it, as an upgrade replaces a daemon of an older version today, and starts its
own. A pre-spec binary that is still in use can start a daemon there again;
the next release command replaces it once more. Nothing of either is lost,
because the two use different database files.

Not channel-scoped: the user-authored configuration (`config.toml`, see
[Configuration.md](Configuration.md)), which AH does not migrate. The
credential store (`~/.config/agent-harbor/credentials` and its platform
variants) is decided in [open question 1](#open-questions).

### Explicit overrides

The existing path overrides keep their meaning and win over the channel's
defaults: `AH_HOME` (whose databases are `$AH_HOME/state.e2.db` and
`$AH_HOME/daemon.e2.sqlite`) and `AH_DAEMON_DB_PATH` (an exact file)
([State-Persistence.md](State-Persistence.md#db-locations)),
`AH_DAEMON_PID_FILE`, `AH_DAEMON_CONTROL_SOCK`, `AH_SOCKET_DIR`,
`AH_TASK_MANAGER_PIPE`, `AH_REST_PORT`, and the directory overrides listed in
`ah_core::state_roots::EXPLICIT_DIRECTORY_OVERRIDES` (`AH_CACHE_HOME`,
`AH_RECORDINGS_DIR` and the others). An override is a location, not an
opt-in. What a build may do with the store it finds there is decided by the
store's [identity stamp](#store-identity-and-classification): a store stamped
by another channel is not opened without
[`AH_SHARE_RELEASE_STATE=1`](#sharing-release-state), and a store without a
stamp is never used or written in place ([class `unstamped`](#classes)).

### Sharing release state

Serves: DBISO-AREQ3.

`AH_SHARE_RELEASE_STATE=1` makes a dev or integration build resolve the
release column. It is the only opt-in, and it is documented in
[CLI/state.md](CLI/state.md#environment). It is an environment variable on
purpose: when a launcher strips it, the build falls back to its own state,
which is the safe direction. Release builds ignore it.

A store is **owned** by the channel its identity stamp names. A build opening
a store owned by another channel is **sharing** it. A sharing build:

- opens the store read-write only when its class is `current` or `ahead`
  (the store's history already contains every migration the build embeds);
- otherwise does not open it: the store is unavailable for this run, and the
  build prints the [sharing refusal](#messages) naming each pending version;
- never creates, migrates, repairs, imports into or re-stamps the store.

A build without the opt-in that an override leads to a store owned by another
channel does not open it, and prints the [override refusal](#messages).

## Store identity and classification

Serves: DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ8, DBISO-AREQ13.

Each store created by a build that implements this spec carries a one-row
table, `ah_store_identity`, written in the same transaction as its first
migration:

| Column         | Meaning                                                 |
| -------------- | ------------------------------------------------------- |
| `store`        | `daemon` or `state`                                     |
| `channel`      | channel of the build that created it                    |
| `checkout`     | checkout id, or empty for `release` and `integration`   |
| `schema_epoch` | the [schema epoch](#schema-epochs) the store belongs to |
| `created_by`   | full version string of the creating build               |
| `created_at`   | RFC 3339 UTC                                            |

The tracking table of such a store also records, per applied migration, the
full version string of the build that applied it (`applied_by`), and a table
`ah_store_imports` records every import into the store (source path, source
class, time, importing build, the source's size and modification time (main
file and `-wal`), whether the rollout notice was shown, and the
[import result](Local-State-Recovery.md#import)). These are
runner tables: no import policy copies them, and no consumer lists them as
product markers.

### Classes

On every open, under the store's migration lock, the runner classifies the
store against the build's embedded set before applying anything:

| Class          | Condition                                                                                                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `absent`       | no file at the store's location                                                                                                                                                                         |
| `current`      | stamp matches the build (store, channel, checkout, epoch); every recorded row is embedded with the same checksum; nothing pending                                                                       |
| `behind`       | stamp matches; every recorded row is embedded with the same checksum; some embedded migrations are pending                                                                                              |
| `ahead`        | stamp matches; every embedded migration is recorded with the same checksum; the extra rows all have versions above the build's newest                                                                   |
| `unrecognized` | a stamp of another store kind, checkout or epoch, or of another channel when the build is not sharing; or, with a matching stamp, a missing, modified or back-dated row                                 |
| `unstamped`    | a non-empty SQLite database without `ah_store_identity` at the store's location: a file a build that predates this spec wrote, named by `AH_DAEMON_DB_PATH`, or a legacy file copied into place by hand |
| `unreadable`   | not a SQLite database, fails `PRAGMA quick_check`, or the runner's own tables are malformed                                                                                                             |

The classification and the offending versions, each tagged `missing`,
`modified` or `back-dated` with its `applied_by` and `applied_at` when known,
are one value (`StoreClassification`) that the messages, the daemon's state
report and `ah health` all print from.

### Behaviour by class

| Class          | Owner build                                                                                                   | Sharing build                |
| -------------- | ------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `absent`       | [create it](Local-State-Recovery.md#creating-a-store), importing from the legacy file where that applies      | unavailable                  |
| `current`      | open read-write                                                                                               | open read-write              |
| `behind`       | apply pending migrations, open read-write                                                                     | unavailable, sharing refusal |
| `ahead`        | open read-write without applying anything; report "written by a newer build"                                  | open read-write              |
| `unrecognized` | [unavailable](#unavailable-stores); nothing written                                                           | unavailable; nothing written |
| `unstamped`    | unavailable; nothing written; [repairable](Local-State-Recovery.md#repair) except through `AH_DAEMON_DB_PATH` | unavailable                  |
| `unreadable`   | unavailable; nothing written                                                                                  | unavailable                  |

`ahead` is safe to write for the release channel because release migrations
within an epoch are backward compatible: every promotion checks them against
the statement allow-list and runs the rollback test against the newest
releases ([Database-Promotion-Gates.md](Database-Promotion-Gates.md#rules)). For the
integration and dev channels, whose migrations are only statically checked
for backward compatibility, it carries no guarantee (DBISO-AREQ13); refusing
it there would turn every pin rollback into an outage.

No class leads to an automatic change of the file. `unrecognized`,
`unstamped` and `unreadable` stores change only through
[`ah state repair`](Local-State-Recovery.md#repair) or, for a different target,
[`ah state import`](Local-State-Recovery.md#import).

## Unavailable stores

Serves: DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ7.

A store is **unavailable** to a process when its class is `unrecognized`,
`unstamped` or `unreadable`, or when the process is sharing and would have to
migrate it. Then:

- **Nothing is written.** The process does not migrate, stamp, checkpoint or
  rename the file. It reads only the tracking and identity tables, from a
  connection opened read-only (`mode=ro`) with checkpoint-on-close disabled.
- **Every command says so.** Every `ah` command prints the
  [refusal banner](#messages) on stderr, once, before its own output, for each
  unavailable store of its channel: the store, the path, the class, the
  offending versions and the exact repair command. It takes the state
  database's class from its own open and the daemon database's from the
  daemon handshake (or from its own read-only classification when no daemon
  answers). `ah health` and `ah state` print the same content in their own
  format instead.
- **The daemon starts.** Subsystems on an available store run normally. Each
  subsystem on an unavailable store reports itself unavailable in the
  daemon's state report, and every request that needs it fails with
  `StoreError::Unavailable { store, path, class }`, which the CLI prints with
  the banner's repair line. No subsystem serves empty data in place of an
  unavailable store.
- **Callers that swallow open failures today surface them.**
  `LaunchAccountAffinity::open` and the session registration in launch paths
  fail the launch with the error instead of logging a warning and continuing.
- **Account selection does not run blind.** A launch that would choose among
  several stored accounts while the daemon database is unavailable fails with
  the [account-selection refusal](#messages); naming the account explicitly
  (`--account`) skips the choice. The multi-account policy of
  [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)
  works with zero telemetry, but an unavailable store is not missing
  telemetry: it is a refused database, and the operator has a one-command fix.
- **`ah health` reports `error`** for the store, with the same repair command.

**No read-only serving mode.** A build does not serve reads from a store it
does not recognize. The only case in which a foreign history can be shown to be
harmless to read is a same-channel, same-epoch store whose extra migrations
were gated as backward compatible, which is class `ahead` and is read-write
already. For any other foreign history, nothing a build can inspect at run
time establishes that its reads mean what they meant: a data migration
rewrites rows without changing the catalog, and a trigger or a changed
constraint is invisible to reads but not to the next write. Serving reads
through column matching would also need a second implementation of every
query. Reads of a refused store happen only inside import (from a staging
copy, through the import policies), which `ah state repair --dry-run` and
`ah state import --dry-run` expose for inspection.

## Creation, rollout import, repair and import

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ13, DBISO-AREQ15.

How a store is created (only when `absent`, under the migration lock, with a
rename as the commit point), the first-run copy-import from the legacy files,
the explicit `ah state repair` procedure with its quarantine, and the import
policies are specified in
[Local-State-Recovery.md](Local-State-Recovery.md).

## Schema epochs

Serves: DBISO-AREQ8, DBISO-AREQ15.

A **schema epoch** is a run of migrations that are each backward compatible
with every earlier release of the same epoch, stored in files named after the
epoch ([§ Database files](#database-files)).

- **Epoch 1** is every database of a build that predates this spec: the legacy
  files, unstamped.
- **Epoch 2** begins with the first release that implements this spec. It
  changes no product schema: its migration set continues epoch 1's in the
  same directories, and only the runner's own tables are added. It differs in
  its file names and in the identity stamp, which is what keeps pre-spec
  builds away from it. Because every epoch-2 store is created fresh and
  filled by import, the switch is also the one point at which migrations on
  `agents` that pre-spec releases applied (every release since `v0.6.2` was
  tagged on `agents`, see [open question 10](#open-questions)) can be
  renumbered without locking those releases out; the first promotion needs
  that ([Database-Promotion-Gates.md § The first promotion](Database-Promotion-Gates.md#the-first-promotion)).
- **Epoch 3 and later** are started by a change that cannot be backward
  compatible (dropping or renaming a table or column, changing a type or a
  constraint on existing rows, rewriting the meaning of existing data). Its
  migrations live in their own directory and begin with a genesis; its files
  are `daemon.e<N>.sqlite` and `state.e<N>.db`; the creation of an epoch-N
  store imports from the newest lower-epoch file in the same root and leaves
  that file untouched ([§ Creating a store](Local-State-Recovery.md#creating-a-store)).

Releases of the older epoch keep working on their own file. What a newer
epoch writes after the conversion is not visible to them. That is the price
of a breaking change, and it is paid only when one is made. The promotion
gate's rollback test checks exactly this for an epoch-starting change
([Database-Promotion-Gates.md § Rollback test](Database-Promotion-Gates.md#rollback-test)).

## Migration discipline

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ11, DBISO-AREQ14, DBISO-AREQ8.

The rules that release builds rely on (frozen from `dev` on, version order at
promotion, backward compatibility within an epoch, exact embedding, release
builds only from `dev` and `stable`) and the gates that enforce them, including
the fixture corpus and its upgrade and rollback tests, are specified in
[Database-Promotion-Gates.md](Database-Promotion-Gates.md). The contributor
procedure is in [Database-Migrations.md](../docs/Database-Migrations.md).

## Messages

Serves: DBISO-AREQ6, DBISO-AREQ7, DBISO-AREQ3, DBISO-AREQ5.

The wording below is normative up to the values. `<store>` is `daemon
database` or `state database`.

Refusal banner, printed by every command for each unavailable store:

```text
ah: error: the daemon database ~/.local/share/agent-harbor/daemon.e2.sqlite has a migration history this build does not recognize; it is not used and nothing was written to it:
ah:   missing from this build: 20261024000100 (applied 2026-10-24T07:12:03Z by 0.7.2-dev+5296e9b57.agents (debug, 2026-10-24, channel dev))
ah:   modified: 20261021000001
ah:   back-dated: 20261017000200, 20261018000001
ah: sessions, account selection and everything else that needs this database fail until it is repaired:
ah:   ah state repair --store daemon --stop-daemon
ah: (the original is kept in ~/.local/share/agent-harbor/quarantine/; add --dry-run to see what would be imported)
```

For `unstamped` and `unreadable`, the first line says `has no identity stamp
(it was created by a build that predates channel isolation)` or `is not a
readable SQLite database`, and the version lines are omitted. For an
`unstamped` file named by `AH_DAEMON_DB_PATH`, the command lines are
`point AH_DAEMON_DB_PATH at a new file, then: ah state import <path>`.

Rollout notice, printed once by the process that created the store:

```text
ah: first run of this release: imported the daemon database ~/.local/share/agent-harbor/daemon.sqlite into ~/.local/share/agent-harbor/daemon.e2.sqlite (1243 of 1243 sessions, 88 of 88 account-limit windows; 0 tables failed)
ah: the original was not modified; releases before channel isolation keep using it
```

Repair report:

```text
ah: repaired the daemon database ~/.local/share/agent-harbor/daemon.e2.sqlite:
ah:   kept the original in ~/.local/share/agent-harbor/quarantine/20261025T081500Z-daemon.e2.sqlite/
ah:   imported 1243 of 1243 sessions, 88 of 88 account-limit windows; 2 tables not imported (see `ah health`)
```

Sharing refusal:

```text
ah: this dev build is using release state (AH_SHARE_RELEASE_STATE=1) and would have to migrate the daemon database ~/.local/share/agent-harbor/daemon.e2.sqlite:
ah:   pending in this build: 20261024000200
ah: release state is never migrated by another channel; the daemon database is unavailable for this run
```

Override refusal (store owned by another channel, no opt-in):

```text
ah: AH_DAEMON_DB_PATH points this dev build at ~/.local/share/agent-harbor/daemon.e2.sqlite, which the release channel owns; not opening it. Set AH_SHARE_RELEASE_STATE=1 to share it, or point AH_DAEMON_DB_PATH elsewhere
```

Account-selection refusal:

```text
ah: error: not choosing among 4 stored claude accounts: the daemon database is unavailable (unrecognized migration history), so account-limit data is unknown
ah:   repair it: ah state repair --store daemon --stop-daemon
ah:   or name the account: --account <name>
```

## `ah health`

Serves: DBISO-AREQ6, DBISO-AREQ11.

`ah health` classifies each store from a read-only connection and never
creates, migrates, repairs, imports into or stamps one. A **Local state**
section, one entry per store, plus the build:

- build channel, checkout id (dev), schema epoch, embedded head version and
  set digest per migration root;
- per store: path, identity stamp, class, offending versions, mode
  (`read-write`, `shared`, `unavailable`), for `ahead` the newest
  `applied_by`, and the newest import (source, time, counts, failures);
- status: `ok` for `current` and `ahead`; `warn` while sharing, when the
  newest import of the store has failed tables, or when the legacy file the
  store was imported from changed after the import; `error` for an
  unavailable store. The suggested action names the exact command
  (`ah state repair --store daemon --stop-daemon`, `ah state import <path>`).

`ah health --json` carries the same as `local_state.build` and
`local_state.stores[]` with the field names above in snake case. The terminal
formatting is in [CLI/state.md](CLI/state.md#ah-health-local-state).

## Open questions

1. **Decision Needed: the credential store.** The credential vault under
   `~/.config/agent-harbor/credentials` is written by AH and carries
   per-record format versions (`DEVICE_FORMAT_VERSION` in `ah-vault`), so a
   newer build can write records an older one refuses. Channel-scoping it
   follows DBISO-AREQ2, but leaves every new channel without logins.
   Proposed: scope it per channel; a dev or integration build reads (never
   writes) the release vault under `AH_SHARE_RELEASE_STATE=1`; a host that
   moves between channels carries its logins with the existing
   `ah credentials export` / `import`.
2. **Resolved 2026-10-25 (operator): what freezes a migration.** Freezing on
   every integration ref, `agents` included, is replaced by freezing at `dev`
   (DBISO-AREQ9). Migrations on `agents` and branches may be rewritten.
3. **Resolved 2026-10-25 (operator): automatic repair.** There is none. A
   build never rebuilds or swaps a database by itself; an unrecognized store
   is refused loudly and repaired by `ah state repair` (DBISO-AREQ5).
4. **Resolved 2026-10-25 (operator): a file-name break at the first
   implementing release.** Adopted as epoch 2 (`daemon.e2.sqlite`,
   `state.e2.db`) with an automatic copy-import from the legacy files
   ([§ Rollout](Local-State-Recovery.md#rollout-the-first-release-with-channel-isolation)).
5. **Decision Needed: verifying Nix release builds.** Resolved 2026-10-25
   (operator) in part: packages of `agents` and branch commits are
   `integration`, not `release`. Remaining: a Nix build cannot check that the
   revision it is given is on `dev` or `stable`, so `ah-release` relies on the
   pinner. Options: accept (proposed; the release workflows check, and the
   default output is the safe `integration`); or have the promotion workflow
   publish signed release closures that fleets consume from a binary cache
   instead of evaluating the flake.
6. **Decision Needed: the promotion gate as a required check.** A push
   ruleset on `agents` is no longer needed: `agents` may rewrite migrations,
   and `dev` already lands only through pull requests with required checks.
   Proposed: add the gate's job (`migration-promotion-gate`) to the required
   status checks of `dev` and `stable` in the repository's branch protection.
   It runs in its own workflow, because `ci.yml` triggers only on pull
   requests into `dev` and the merge queue today, not on pull requests into
   `stable` ([Database-Promotion-Gates.md § Gates by branch](Database-Promotion-Gates.md#gates-by-branch)).
7. **Decision Needed: feature-branch Nix builds.** A Nix package of a feature
   branch is `integration` and shares the integration state with the `agents`
   pins on that machine. When the branch's migrations collide with
   `agents`'s, the store is refused and repaired (DBISO-AREQ13). Keying
   integration state per branch is not possible inside a Nix build. Proposed:
   accept.
8. **Decision Needed: fleet pins.** Fleets pin integration builds today, which
   now means no compatibility guarantee across migration rewrites on `agents`.
   Recommended: pin commits on `dev` with `ah-release`; or keep pinning
   `agents` and accept integration semantics (refusal plus `ah state repair`
   after a rewrite).
9. **Decision Needed: moving a host from integration to release.** The
   release store is imported from the legacy files, not from the integration
   store. Proposed: document `ah state import` of the integration store's file
   as the switch-over step rather than importing it automatically, since an
   integration database is the one kind whose history a release is not meant
   to trust.
10. **Decision Needed: release tags not on `dev` or `stable`.** Checked
    2026-10-25 against `origin`: `v0.6.0` is on `stable`, `v0.6.1` on `dev`;
    `v0.6.2` to `v0.6.5` and `v0.6.9` to `v0.6.16` (the newest) are reachable
    only from `agents`, and `v0.6.6` to `v0.6.8` from no branch. `dev`'s tip
    (`2db5ad456`) dates from 2026-10-15 and `stable`'s (`78bd7df79`) from
    2026-09-29. So every release of the last three weeks was tagged on
    `agents`, which the branching policy already disallows ("Tag releases from
    commits reachable from `stable`") and which the release workflow will
    refuse under this spec. Those installations are pre-spec and are covered
    by the rollout import. Consequence: the first epoch-2 release requires an
    `agents` to `dev` promotion first, and releasing from `agents` stops.
    Proposed: confirm that release tags must be on `dev` or `stable` from now
    on.

The fixture corpus has its own open questions (repository name, retention,
PostgreSQL) in
[Database-Promotion-Gates.md § Open questions](Database-Promotion-Gates.md#open-questions).

## Implementation

Planned entry points (none exist yet):

- Channel and checkout id: `crates/ah-domain-types/build.rs`, `BUILD_CHANNEL`;
  the `ah-release` output and the channel arguments in
  [`nix/packages.nix`](../nix/packages.nix); the ancestry check in the release
  workflows.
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
- Classification, stamp, `applied_by`, `ah_store_imports`:
  `crates/ah-db-migrations` (`plan.rs`, `runner.rs`).
- Store creation, repair and import: `crates/ah-local-db/src/state_repair.rs`,
  `ImportPolicy` beside each store's schema.
- Unavailable stores: `StoreError::Unavailable` in `ah-local-db`; the launch
  paths in `crates/ah-cli/src/agent/session_affinity.rs` and
  `credential_selection.rs`.

## Key Integration Tests

Planned; listed with their milestones in the milestone file (DBISO-M9 holds
the end-to-end set, DBISO-M8 the fixture gate).
