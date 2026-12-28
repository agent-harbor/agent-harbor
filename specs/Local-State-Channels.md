---
title: Local State Build Channels and State Roots
status: Draft
last_updated: 2026-11-04
---

# Local State Build Channels and State Roots

> **Status:** 🚧 In progress: the build channels, the checkout id and the
> release refs exist (DBISO-M1, rollout step 1: no state-root resolver reads
> the channel yet; a `release` build ignores `AH_DEV_MODE` when it resolves
> paths); the state roots, test processes and the handshake refusal are
> planned. Part of the DBISO initiative: the requirements, the
> lineages and the store classes are in
> [Local-State-Isolation.md](Local-State-Isolation.md); the milestones are
> DBISO-M1 to DBISO-M3 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).

## Build channels

Serves: DBISO-AREQ1, DBISO-AREQ2, DBISO-AREQ11, DBISO-AREQ13.

A **build channel** is a compile-time constant of every AH binary
(`ah_domain_types::BUILD_CHANNEL`), set from the build-time variable
`AH_BUILD_CHANNEL` by the `ah-domain-types` build script. It is never read
from the environment, the working directory or the git state at run time.

| Channel   | Which builds                                                                                                                                                                                                                                                                   | How it is set                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `release` | Packaged builds of a clean commit on a [release ref](#release-refs): the release workflow's installers and archives, and the Nix release outputs (`packages.<system>.ah-release`, `agent-harbor-release`, `agent-harbor-macos-app-release`; [§ Rollout order](#rollout-order)) | `.github/workflows/release.yml` first checks, with full history, that the commit is an ancestor of a release ref and that the checkout is clean; only then do its build jobs run with `AH_BUILD_CHANNEL=release` (Cargo `just build-*` and Nix alike). `publish-release.yml` checks the same for the run it publishes. The Nix release outputs build every binary that links `ah-domain-types` with `AH_BUILD_CHANNEL=release` and refuse to evaluate for a dirty tree (`self.dirtyRev`) or for a source with no committed revision (no `self.rev`: a `path:` flake, a tarball) |
| `dev`     | Every other build: `cargo build`, `just`, IDE builds, CI test builds, test binaries, the default Nix outputs (`packages.<system>.ah`, `agent-harbor`, `agent-harbor-macos-app` and those built from them)                                                                      | Default when `AH_BUILD_CHANNEL` is unset; the default Nix derivations set `dev`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |

The build script fails on any other value and emits
`cargo:rerun-if-env-changed=AH_BUILD_CHANNEL`. The defaults lean the safe way:
a mis-packaged build is `dev` and starts on empty dev state, and says so
([dev state notice](Local-State-Messages.md#dev-state-notice)). Fleets pin
the release outputs, and switch to them before dev builds get roots of
their own ([§ Rollout order](#rollout-order)). A Nix build cannot see
git history, so selecting a release output is the pinner's statement that the
revision is on a release ref; the release workflows check it themselves. The
one other release-channel build of a commit not yet on a release ref is the
promotion gate's candidate build, which is never published
([Database-Promotion-Gates.md § Fixture tests](Database-Promotion-Gates.md#fixture-tests)).

The channel is part of the version string, as a field after the build date
(`0.7.2 (release, 2026-10-24, channel release)`; the first slot stays the
Cargo profile, see
[Versioning-Strategy.md](Versioning-Strategy.md#version-string-formats); a
dev build appends its checkout id: `channel dev, checkout 0123456789ab`), of
the daemon's PID file (`"channel"`, `"checkout_id"`) and of the daemon
handshake. The channel is also the build type of
[Versioning-Strategy.md § Build Identification](Versioning-Strategy.md#build-identification):
a `release`-channel build reports the plain version (`0.7.2`), tagged or not,
and a `dev` build `0.7.2-dev` with its git metadata.

A dev build carries a **checkout id**. A Cargo build fixes it at build time: the first 12 hex
digits of the SHA-256 of the canonical absolute path of the Cargo workspace
root it was built from. A `release` build has no checkout id. Two worktrees therefore never share dev
state, and one worktree keeps its dev state across rebuilds and branch
switches.

A Nix build gets its checkout id when it **starts**, by the same rule, from the
worktree it is started for. The dev shell and the wrappers of the dev outputs pass
that path. It is never an input of the build, so worktrees at one revision still
share one build. Four details are added here:

- Only a Nix `dev` build reads the passed path or id; a Cargo build keeps its own. A
  value that is not an absolute path, or 12 hex digits, is refused. It only chooses
  among dev state directories: the channel stays a compile-time constant
  (DBISO-AREQ2).
- A dev shell sets the path on entry and replaces an inherited path or id. A Nix
  build started from another worktree's shell uses that shell's dev state.
- A launch that strips AH's environment variables, as `ah agent start` does, passes
  the id on to the AH processes below it.
- A Nix build that is started for no worktree uses one fixed id, `000000000000`, and
  says so in its [dev state notice](Local-State-Messages.md). It does not guess a
  worktree from the working directory.

_Design choice, 2026-12-21._ ☐ Not yet built: today a Nix build takes its id at build time from the flake
revision (`self.rev`, else `self.dirtyRev`, else `self.narHash`), which the
derivation passes to the build script as `AH_BUILD_CHECKOUT_REVISION`. No
state directory uses the id yet; with this one, two worktrees at one revision would
share dev state, and each commit would start with an empty one.

The `AH_DEV_MODE` worktree suffix
([`get_worktree_suffix`](../crates/ah-domain-types/src/workspace.rs)) stops
selecting state directories and runtime endpoints. Today it is applied by
`ah_domain_types::ah_state_base_dir`, `Database::default_daemon_path`, the
daemon paths in [`ah-server/src/paths.rs`](../crates/ah-server/src/paths.rs),
the default log files (`ah_logging::get_standard_log_path`: the daemon's
`daemon.log` and every other component log move to
`${XDG_DATA_HOME:-~/.local/share}/agent-harbor/<suffix>/` on Linux,
`~/Library/Logs/agent-harbor/<suffix>/` on macOS and
`%APPDATA%\agent-harbor\<suffix>\` on Windows, so a worktree's daemon
never writes the user's own daemon log; before 2026-11-05 only its state was
namespaced, and a worktree daemon on a macOS host wrote the primary's
`~/Library/Logs/daemon.log` for twelve days; nothing moves the logs a
worktree wrote at the old location, and a reader of a dev-mode daemon's log
looks in the namespace), the recordings root
(`ah_core::session_report_file::session_recordings_root`, which the daemon's
`ah_server::recorder::default_recordings_dir` and the direct launcher's
recorder use: `<data dir>/agent-harbor/<suffix>/recordings/`; a namespaced
daemon indexes and summarizes only that directory, never the primary's
`recordings/`), the ACP socket in
`ah-acp-bridge` and the Windows task-manager pipe name in
`ah_core::task_manager_wire`, only when `AH_DEV_MODE=1` and the working
directory is inside a git worktree: a run-time, cwd-dependent heuristic, which
DBISO-AREQ2 rules out. A process whose working directory is removed under it
keeps the suffix of the last directory it resolved
(`ah_domain_types::workspace::detect_workspace_root`): before 2026-11-23 it
fell back to no suffix, so a dev-mode daemon whose fixture repository a test
removed could resolve its recordings root in the primary root while its
database stayed in the namespace, and index the user's own recordings into it
(issue of 2026-11-20, resolved). The checkout id replaces it. Until then a
`release` build ignores the suffix whatever its environment, so an installed `ah` run
from a shell that loaded a dev environment uses the user's primary daemon and
state; the suffix is for dev builds and explicit dev-build tests only.
For the same reason a `release` build resolves the FS-snapshots daemon socket
as if `AH_DEV_MODE` were unset, in the client and in every daemon it starts.
`AH_DEV_MODE` keeps one other meaning in both channels: the FS-snapshots
daemon's `--unrestricted` default, which applies only behind a per-user
socket, never on the system-wide one a `release` build may now serve.

Decisions of 2026-11-04
([issue](../issues/2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon.org)):
the fleet's `ah <agent>` sessions never use a dev shell's isolated daemon, only the
user's primary daemon, which rollouts upgrade. Isolated daemons are for
explicit dev-build tests; upgrading one that holds live sessions falls under
the [Live-Upgrades](Live-Upgrades.md) policy.

### Release refs

Serves: DBISO-AREQ1, DBISO-AREQ10.

The **release refs** are the branches whose commits may be released. They are
listed once, in the tracked file `release-refs.toml`, which the release
workflows, the migration hooks and the promotion gate read:

| Phase                            | Release refs              | Frozen migrations ([the freeze set](Database-Promotion-Gates.md#the-freeze-set))                                                                                                                                                  | Where tags and fleet pins come from                            |
| -------------------------------- | ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| **Interim** (now, see the plan)  | `agents`, `dev`, `stable` | those at the tip of `origin/dev`; none on `agents`, where a rewrite that affects a released build ships with a flatten ([§ Release refs outside the `dev` gates](Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)) | `agents`; fleets pin the release outputs of an `agents` commit |
| **Steady state** (after it ends) | `dev`, `stable`           | those at the tip of `origin/dev` (DBISO-AREQ9)                                                                                                                                                                                    | `dev` and `stable`                                             |

The interim is a constraint of the current campaign: the operator's
decision, the facts it rests on and the conditions for ending it are in the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
The commit that ends it removes `agents` from `release-refs.toml`. From then
on no `agents` build is released, so a rewrite of a migration that is not on
`dev` needs no flatten (DBISO-AREQ9), and a packaged build of an `agents`
commit, if anyone makes one, must use the default output, which is `dev`.

### Rollout order

<!-- cspell:ignore realise -->

Serves: DBISO-AREQ1, DBISO-AREQ5, DBISO-AREQ17.

Fleet hosts build the default Nix outputs (`ah`, and `agent-harbor` or
`agent-harbor-macos-app`) today, and from DBISO-M1 on those outputs are
`dev`. A host still building them once dev builds have roots of
their own (DBISO-M2) would start on empty dev state while its history sits in
the release roots. So the steps land in this order, each after the previous
one is complete:

1. **DBISO-M1 lands on `agents`.** `ah-release` exists and the channel is
   compiled in and printed by `--version`, but no resolver reads it yet:
   both outputs still use the release roots.
2. **Every fleet switches its pins to the release outputs** of a step-1
   commit or later, every component together and all from one revision,
   since a component left on its default output keeps running a dev
   build:

   | Component                                                                                                                                                                                                                | Default (dev) output                             | Release output pinned                                    |
   | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------ | -------------------------------------------------------- |
   | The home CLI (`ah`, `llm-api-proxy`), every system                                                                                                                                                                       | `packages.<system>.ah`                           | `packages.<system>.ah-release`                           |
   | The Linux daemon package: the `package` of the NixOS modules that run `ah`, such as the fleet hub's `services.agent-harbor.fleet-hub.package` (`nix/nixos-modules/ah-fleet-hub.nix`, default `agent-harbor`), Linux only | `packages.<system>.agent-harbor`                 | `packages.<system>.agent-harbor-release`                 |
   | The macOS app, with its bundled CLI and daemon, `aarch64-darwin` only                                                                                                                                                    | `packages.aarch64-darwin.agent-harbor-macos-app` | `packages.aarch64-darwin.agent-harbor-macos-app-release` |

   `agent-harbor-release` contains the `ah-release` build itself, so the
   daemon and the hub run the very binary of the home CLI. The app records
   `ah-release` of `aarch64-darwin` as its same-build CLI, and its bundled
   CLI is built from the same source with the same release channel, cargo
   profile and version (it is not the same derivation: the bundle needs a
   relocatable, unwrapped CLI). `just test-nix-package-channel` checks all
   of this. The step is complete when, on every host, `ah --version`
   reports `channel release` for the home CLI and every per-user daemon
   runs a release build, recorded in the milestone file.

   A daemon is checked as the running process, not the installed package:
   one still running from the old store path after the switch does not
   count. Either its PID file (`server.pid` in the AH state directory, or
   `$AH_HOME/server.pid`;
   [`ah-server/src/paths.rs`](../crates/ah-server/src/paths.rs); the
   `daemon.pid` beside it is a copy the daemon writes for older clients) has
   `"channel": "release"`, which the daemon writes about itself (a file
   without `channel` comes from a daemon older than step 1), or the
   daemon's executable (`/proc/<pid>/exe` on Linux) reports
   `channel release` to `--version`. A host with no daemon running is
   complete once its activation pointer (`current.json` in the activation
   store) names the release package. A daemon with its own explicit
   `AH_HOME` or `AH_DAEMON_DB_PATH`, such as the fleet hub's (its module
   sets `AH_HOME`), is isolated, because
   [explicit overrides](#explicit-overrides) keep their meaning: it is
   outside step 2, though its package moves with the pin. So are system
   services that do not open AH's per-user state, such as the
   `ah-fs-snapshots-daemon` units.

   Switching the pin does not replace a running daemon; it keeps running
   from the old store path
   ([Daemon-Hot-Upgrades.md § Nix](Daemon-Hot-Upgrades.md#nix)). The
   handover is that section's external-immutable activation, GC root
   first:

   ```text
   nix-store --add-root <pin> --indirect --realise <release package>
   <release package>/bin/ah server activate-installed-version \
     --installed-version-dir <release package> \
     --storage-mode external-immutable --runtime-channel nix \
     --activation-store <store> --runtime-pin <pin>
   ```

   The Home Manager, NixOS user-daemon and nix-darwin modules
   (`nix/home-manager-module.nix`, `nix/nixos-modules/ah-user-daemon.nix`,
   `nix/darwin-module.nix`) run both on every switch; a fleet that installs
   the packages without them runs both itself after each pin switch.
   Running sessions survive the handover: the successor adopts them
   ([Daemon-Hot-Upgrades.md § Phase 4](Daemon-Hot-Upgrades.md#phase-4-session-adoption)),
   and the old store path must not be garbage-collected while sessions
   started from it run. The fallback is to stop the old daemon and let the
   next `ah` start the release one; agents are not killed, and their
   recorders reconnect to it
   ([Auto-Daemonization.md § Graceful shutdown](Auto-Daemonization.md#graceful-shutdown),
   [§ Foreground reconnection](Auto-Daemonization.md#foreground-reconnection-daemon-restart)).
   A handover defect under load is open (see the plan).

   The handover follows the pin switch promptly, because a release pin can
   add a migration the old daemon lacks (the pin `54db4b6ed` adds
   `20261028000200_issued_svids_session_scope`, which the earlier
   `84e80e76d` lacks). Once a release `ah` migrates the shared database, an
   old daemon that restarts refuses it, which is the DBISO-AREQ1 failure.

3. **DBISO-M2 lands.** Dev builds move to their own roots. A host that missed
   step 2 now runs a packaged dev build: it prints the
   [dev state notice](Local-State-Messages.md#dev-state-notice) on every
   command, `ah health` reports `warn`, and its release state is untouched,
   so switching the pin then loses nothing.
4. **DBISO-M3, DBISO-M4 and the flatten (DBISO-M10) land in one push.**
   Classification requires the identity stamp that only post-flatten builds
   write, so classification without the flatten would refuse every existing
   database as `unrecognized`; the flatten without the reset would refuse
   them too.
5. **Fleets move to a pin of step 4 or later**, all images of a fleet
   together. The first run resets each database and imports its rows
   ([Local-State-Recovery.md § The lineage reset](Local-State-Recovery.md#the-lineage-reset)).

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
`cargo run` as well. `ah agent start` does not strip either variable (neither
is in `INTERNAL_ENV_VARS`).

In a test process the state resolver returns
`StateRootError::TestWithoutExplicitRoot` (naming the store and the variables
that would have set it) instead of any default, for every channel, and never
creates a directory. A shared test-environment helper gives each test an
explicit `AH_HOME`, scratch `HOME`, `_AH_TEST_HOME` and `XDG_*` directories,
and a private runtime directory (`AH_SOCKET_DIR`); where it lives is decided
in DBISO-M2 (`ah-test-paths` is the candidate). If a launcher strips both
variables anyway, the process is an ordinary build of its channel, and a dev
build still never reaches release state, because the channel is compiled in.

The REST port is a test-runner default, not a resolver rule. The
`isolate-rest-port` setup script in `.config/nextest.toml` exports
`AH_REST_PORT=0` to every test process, so a daemon that a test starts,
directly or through a command that auto-starts one, binds a port assigned
by the operating system. It does not probe the
[REST port range](#state-roots) that every daemon on the host shares. A test
about that probe removes the variable from the daemon it starts. A test
that names a port with `--rest-port` removes it too, because `AH_REST_PORT`
outranks the flag.

The managed configuration layer is test-runner state of the same kind:
`scripts/run-test-suite.sh` exports `AH_MANAGED_CONFIG`, when it is unset,
naming a file in the run's temp root that nothing creates, so no test process
loads the host's per-account managed file
([Configuration.md § "The managed layer"](Configuration.md#the-managed-layer));
a value the caller set is kept; one an enclosing run's default left is
replaced, as for `AH_HOME` and the socket paths. A test of the default
per-account derivation unsets the variable itself and points the system file
into a temporary tree.

## State roots

Serves: DBISO-AREQ2, DBISO-AREQ4, DBISO-AREQ5.

One resolver (`ah_domain_types::state_layout`) computes every AH-written
location from three inputs: the channel, the checkout id and an environment
lookup. Every store, the credential store, the sandbox's sensitive-path set
([`agent_harbor_state.rs`](../crates/ah-domain-types/src/agent_harbor_state.rs)),
the branch-view list of live state directories
([`ah_core::state_roots`](../crates/ah-core/src/state_roots.rs)) and the
daemon's runtime paths take their paths from it, so they cannot disagree.

The release column is the existing layout, unchanged. The dev column replaces
the application directory name (`agent-harbor`, `.agent-harbor`,
`agentharbor`, `io.agentharbor`, `AgentHarbor`, `ah`) with the same name plus
`-dev`, followed by `<checkout>`:

| Root                                             | Platform | `release`                                                         | `dev`                                                                    |
| ------------------------------------------------ | -------- | ----------------------------------------------------------------- | ------------------------------------------------------------------------ |
| state (`state.db`, `server.pid`)                 | Linux    | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/`                 | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor-dev/<checkout>/`         |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`             |
|                                                  | Windows  | `%LOCALAPPDATA%\agent-harbor\`                                    | `%LOCALAPPDATA%\agent-harbor-dev\<checkout>\`                            |
| data (`daemon.sqlite`, recordings)               | Linux    | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor/`                  | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor-dev/<checkout>/`          |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/`                     | `~/Library/Application Support/agent-harbor-dev/<checkout>/`             |
|                                                  | Windows  | `%APPDATA%\agent-harbor\`                                         | `%APPDATA%\agent-harbor-dev\<checkout>\`                                 |
| credential store (`credentials/`)                | Linux    | `${XDG_CONFIG_HOME:-~/.config}/agent-harbor/credentials/`         | `${XDG_CONFIG_HOME:-~/.config}/agent-harbor-dev/<checkout>/credentials/` |
|                                                  | macOS    | `~/Library/Application Support/agent-harbor/credentials/`         | `~/Library/Application Support/agent-harbor-dev/<checkout>/credentials/` |
|                                                  | Windows  | `%APPDATA%\agent-harbor\credentials\`                             | `%APPDATA%\agent-harbor-dev\<checkout>\credentials\`                     |
| cache                                            | all      | the platform cache directory's `agent-harbor/`                    | its `agent-harbor-dev/<checkout>/`                                       |
| managed agent homes                              | all      | `~/.agent-harbor/`                                                | `~/.agent-harbor-dev/<checkout>/`                                        |
| control and ACP sockets                          | Linux    | `$XDG_RUNTIME_DIR/agentharbor/` (else the local data directory's) | `$XDG_RUNTIME_DIR/agentharbor-dev/<checkout>/`                           |
|                                                  | macOS    | `~/Library/Caches/io.agentharbor/`                                | `~/Library/Caches/io.agentharbor-dev/<checkout>/`                        |
|                                                  | Windows  | `%LOCALAPPDATA%\AgentHarbor\`                                     | `%LOCALAPPDATA%\AgentHarbor-dev\<checkout>\`                             |
| task-manager socket                              | Linux    | `${XDG_RUNTIME_DIR:-/tmp}/ah/`                                    | `${XDG_RUNTIME_DIR:-/tmp}/ah-dev/<checkout>/`                            |
|                                                  | macOS    | `${TMPDIR:-/private/tmp}/ah/`                                     | `${TMPDIR:-/private/tmp}/ah-dev/<checkout>/`                             |
|                                                  | Windows  | pipe `\\.\pipe\agent-harbor-task-manager`                         | pipe `\\.\pipe\agent-harbor-task-manager-dev-<checkout>`                 |
| long socket path fallback (Unix)                 | all      | `/tmp/io.agentharbor/`                                            | `/tmp/io.agentharbor-dev/<checkout>/`                                    |
| REST port probe (`MAX_REST_PORT_ATTEMPTS` = 100) | all      | 3001 to 3100                                                      | 3201 to 3300                                                             |

The dev roots are siblings, not children, of the release roots: deleting
`agent-harbor-dev` never touches release state, and the release roots never
contain dev state. Each database has one location per channel: `daemon.sqlite`
in the data root and `state.db` in the state root, or the
location an [explicit override](#explicit-overrides) names. A build never
creates, opens for use, or falls back to any other file for that store.

One AH-written location deliberately has no channel: the native-session
ownership leases a recorder takes on an agent's native home
([AHR-Event-Fusion.md § Native Session Ownership Invariant](AHR-Event-Fusion.md#native-session-ownership-invariant),
rule 3). That home is the agent's, shared by every build, so a `release` and a
`dev` recorder of the same home and workspace must meet on one lease and see
each other's companion leases; per-channel leases would let both follow a
native session no session map names. The lease
directory holds only empty lock files and no state that DBISO-AREQ2 protects.

`quarantine/` sits beside the store it holds; the reset, repair and import
procedures write there ([Local-State-Recovery.md](Local-State-Recovery.md)):

| Store           | Linux (release)                                              | macOS (release)                                          | Windows (release)                         |
| --------------- | ------------------------------------------------------------ | -------------------------------------------------------- | ----------------------------------------- |
| daemon database | `${XDG_DATA_HOME:-~/.local/share}/agent-harbor/quarantine/`  | `~/Library/Application Support/agent-harbor/quarantine/` | `%APPDATA%\agent-harbor\quarantine\`      |
| state database  | `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/quarantine/` | `~/Library/Application Support/agent-harbor/quarantine/` | `%LOCALAPPDATA%\agent-harbor\quarantine\` |

Dev quarantines sit at the same place in the dev roots; under `AH_HOME` it is
`$AH_HOME/quarantine/`, and beside the file for `AH_DAEMON_DB_PATH`.
`quarantine/` joins the sandbox's sensitive directory names.

**Credential store** (operator decision 2026-10-25: "The credentials store
should follow the general store, but due to syncing algorithms, it would be
easy to sync multiple channels against the same AH server."). Each channel has
its own credential store at the root in the table; the release store is the
existing `credentials/` directory
([Credentials-Management.md § Storage Structure](Credentials-Management.md#storage-structure)).
A channel's store is one more device of the user's vault and gets logins
through the AH server
([Platform-Login-and-Credential-Sync.md § Device Enrollment and Trust](Platform-Login-and-Credential-Sync.md#device-enrollment-and-trust),
[§ Sync Protocol](Platform-Login-and-Credential-Sync.md#sync-protocol),
[`ah credentials sync`](CLI/credentials.md#ah-credentials-sync--push--pull)),
exactly as another machine would: the server orders writes per object, and
the client whose write lost resolves the conflict. The sync
policy is per credential kind and applies unchanged between channels
([Credential-Automation.md § Credential Kinds and Multi-Executor Sync Strategy](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)):
shareable kinds sync by default, while a rotating OAuth login
(`RotatingToken`) stays in the store that holds it unless the operator hands
it over with `--include-rotating`, because two stores refreshing one login
would trip the provider's refresh-token reuse detection (CRED-AREQ6). Without
a server, a dev store starts empty and gets logins the way any new store
does (`ah credentials add` / `import`). `AH_SHARE_RELEASE_STATE` does not
extend to the credential store: it has no migration history a build could
check, so a dev build writing a newer registry format could lock the release
out of it, as a database migration once did.

Not channel-scoped: the user-authored configuration (`config.toml`, see
[Configuration.md](Configuration.md)), which AH does not migrate.

### Runtime endpoints and the handshake

A CLI never connects to, stops or replaces a daemon of another channel: the
paths differ, and the handshake carries the channel, the checkout id and the
build's [genesis](Local-State-Isolation.md#lineages-and-flattens) version, and refuses a daemon whose
values differ from the client's, naming both. This closes the path by which a
launch command replaces a daemon of a different build with its own (read from
the code; not reproduced in the 2026-10-24 investigation).

A daemon that answers on the release endpoints without these fields predates
this spec. A release CLI never uses it: it stops it, as an upgrade replaces a
daemon of an older version today, and starts its own, which then
[resets](Local-State-Recovery.md#the-lineage-reset) the pre-flatten databases.

### Explicit overrides

The existing path overrides keep their meaning and win over the channel's
defaults: `AH_HOME` (`$AH_HOME/state.db`, `$AH_HOME/daemon.sqlite`) and
`AH_DAEMON_DB_PATH` (an exact file)
([State-Persistence.md](State-Persistence.md#db-locations)),
`AH_DAEMON_PID_FILE`, `AH_DAEMON_CONTROL_SOCK`, `AH_SOCKET_DIR`,
`AH_TASK_MANAGER_PIPE`, `AH_REST_PORT`, and the directory overrides listed in
`ah_core::state_roots::EXPLICIT_DIRECTORY_OVERRIDES` (`AH_CACHE_HOME`,
`AH_RECORDINGS_DIR` and the others). An override is a location, not an
opt-in: a store stamped by another channel is not opened without
[`AH_SHARE_RELEASE_STATE=1`](#sharing-release-state), and an unstamped
pre-flatten store reached through an override is reset automatically only by
a release build ([Local-State-Classes.md § Behaviour by class](Local-State-Classes.md#behaviour-by-class)).

### Sharing release state

Serves: DBISO-AREQ3.

`AH_SHARE_RELEASE_STATE=1` makes a dev build resolve the release column for
everything except the credential store. It is the only opt-in, documented in
[CLI/db.md](CLI/db.md#environment). It is an environment variable on purpose:
when a launcher strips it, the build falls back to its own state, which is the
safe direction. Release builds ignore it.

A store is **owned** by the channel its identity stamp names; an unstamped
store by the channel whose default location it is at. A build opening a store
owned by another channel is **sharing** it. A sharing build opens the store
read-write only when its class is `current` or `ahead`; otherwise the store is
unavailable for this run and the build prints the
[sharing refusal](Local-State-Messages.md#sharing-refusal). It never creates,
migrates, resets, repairs, imports into or re-stamps the store. A build
without the opt-in that an override leads to a store owned by another channel
does not open it, and prints the
[override refusal](Local-State-Messages.md#override-refusal).
