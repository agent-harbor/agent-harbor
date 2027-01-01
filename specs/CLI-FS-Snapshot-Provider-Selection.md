<!-- cspell:words containerenv -->

## CLI Filesystem Snapshot Provider Selection

### Purpose

Defines how the AH CLI selects a filesystem snapshot provider for a repository/workspace path. This document consolidates the logic implemented in the `ah-fs-snapshots` crates for reference across CLI commands.

### Scope

Applies to commands that need to determine the snapshot provider for a path (e.g., `ah health`, `ah agent fs status`, sandbox preparation, and time‑travel operations).

### Inputs

- Target path (typically repository root)
- Platform capabilities (feature flags for providers)

### Providers (supported)

- ZFS provider (feature `zfs`): Linux; macOS experimental and hidden.
- Btrfs provider (feature `btrfs`): Linux.
- AgentHarborFS provider: Linux (FUSE), macOS 15.4+ (FSKit) and Windows
  (WinFsp). On macOS, FUSE (FUSE-T or macFUSE) is an experimental transport
  used only for differential diagnosis and performance comparisons: it is
  used only when named (`--fs-snapshots agentharborfs-fuse`), `auto` never
  picks it, it is not part of the product for end users, and its test
  coverage may be more limited (operator, 2026-12-07). It wraps the
  cross-platform FsCore
  overlay with each OS's kernel-to-user dispatch (see
  [AgentHarborFS.md](AgentHarborFS/AgentHarborFS.md) § "Conceptual
  Model"). Its interpose mode is experimental on all three platforms
  (`agentharborfs-interpose`).
- Git provider (shadow commits / in‑place capture semantics)

### Algorithm

1. Validate destination path

- Reject system directories (`/dev`, `/proc`, `/sys`, `/run`) and root (`/`).
- Ensure parent directories are creatable when preparing workspaces; fail early with descriptive errors.

2. Capability detection per provider

- For each enabled provider, call `detect_capabilities(path)` which returns:
  - `kind`: provider kind (Zfs|Btrfs|AgentHarborFs|Git)
  - `score`: numeric score indicating suitability
  - `supports_cow_overlay`: whether CoW overlays are available
  - `provider_data`: provider-specific properties that were extracted from the detection procedure

3. Selection

- Choose the provider with the highest capability `score` among supported providers (ZFS, then Btrfs, then AgentHarborFS, then Git when applicable). If no provider reports capabilities, return an error: "No suitable provider found".

  Per-platform default scoring (relevant when `--fs-snapshots auto`):

  | Platform                             | AgentHarborFS score                                       | Git score | `auto` picks                             |
  | ------------------------------------ | --------------------------------------------------------- | --------- | ---------------------------------------- |
  | **Windows**                          | 80 (WinFSP, host lazy-spawned on first use)               | 10        | **AgentHarborFS / WinFSP**               |
  | **macOS 15.4+**                      | 80 (FSKit, native Apple framework)                        | 10        | **AgentHarborFS / FSKit**                |
  | macOS (no FSKit)                     | 70 (interpose; experimental)                              | 10        | AgentHarborFS                            |
  | Linux                                | 80 if AgentHarborFS FUSE mount already discovered, else 5 | 10        | AgentHarborFS if mount exists, else Git  |
  | any, `agentharborfs-interpose` named | not scored by `auto`; used only when named                | 10        | AgentHarborFS / interpose (experimental) |

  AgentHarborFS wins by default on Windows and macOS because the platform-native overlay path is production-ready and runs at parity with vanilla wall-clock on the bench-nim measurements (see `crates/agentharborfs-microbench` and the bench-nim cell results in `agent-dev`). On Linux the AgentHarborFS FUSE path still requires the daemon to be pre-mounted, so Git remains the auto-selected default there.

4. Working copy strategy

- The selected provider integrates with the requested working copy mode. Available modes:
  - `isolated` (default): Guarantees source repo isolation. The provider tries CoW overlay first, falling back to worktree. Never falls back to in‑place.
  - `cow-overlay`: Explicit CoW overlay (provider‑specific: ZFS clone, btrfs snapshot, AgentHarborFS branch).
  - `worktree`: Explicit git worktree or separate directory.
  - `in-place`: Execute directly in the original working copy (no isolation). Must be explicitly requested.
- Providers map unsupported modes to supported ones (e.g., Git maps `cow-overlay` and `isolated` to `worktree`). The CLI records the resolved `working_copy` and the selected `provider`.

### Inside a devcontainer

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D7″ of the G6 v5 draft, as drafted).

In a devcontainer the container is already the isolation. An agent there
cannot reach the user's machine outside the container, so a snapshot provider
adds no protection to the session's own workspace. Agent Harbor therefore
**prepares a session's workspace without a snapshot provider by default** in a
devcontainer: the session works in place in the container's checkout.

Branching is a different matter. `ah branch create` and `ah agent branch` must
work in every devcontainer, whether or not the session requested fs-snapshots.
Every devcontainer therefore runs AgentHarborFS over the **interpose**
transport, on a persistent store, from the moment the container starts
([Devcontainer-Design.md § Requirements on a devcontainer definition](Nix-Devcontainer/Devcontainer-Design.md#requirements-on-a-devcontainer-definition),
item 5). It needs no device and no added capability. In a devcontainer,
interpose is the provider that `auto` selects for those commands. It is not
the experimental, named-only transport it is on a host.

A fork of a session into a **new** devcontainer, rather than a branch in this one,
is specified in [Devcontainer-Forking.md](Devcontainer-Forking.md).

Agent Harbor runs agents in a devcontainer when `--sandbox` selects a container
(`--sandbox-type devcontainer`). It starts that container itself and decides
what the container holds.

**Detecting a devcontainer.** Agent Harbor is in a devcontainer when:

1. `AH_EXECUTION_ENVIRONMENT` (configuration key `execution-environment`) is
   `devcontainer`. The Agent Harbor devcontainer images and the devcontainer
   launcher set it. `host` forces host behaviour, whatever else holds.
2. Otherwise, when it is `auto` or unset: `REMOTE_CONTAINERS=true` or
   `CODESPACES=true` is in the environment.

`/.dockerenv`, `/run/.containerenv` and container cgroups alone do not make a
devcontainer. In such a container the host rules apply, and `ah health` says so.

**Requesting fs-snapshots.** Fs-snapshots are requested when a provider is
named: `--fs-snapshots <provider>` on the launch, or, when the flag is absent
or `auto`, the `fs-snapshots` configuration key or `AH_FS_SNAPSHOTS` naming one.
A REST session requests them by naming a provider in its workspace's
`snapshot_provider`. An in-container executor requests them by a named
`ExecuteAgentRequest.fs_snapshots`. This is the same test that opts a session
into continuous snapshots
([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)).
`auto` and `disable` request nothing.

| In a devcontainer                               | A session's own workspace (`ah agent start`, a dispatched session)             | `ah branch create`, `ah agent branch`               |
| ----------------------------------------------- | ------------------------------------------------------------------------------ | --------------------------------------------------- |
| nothing requested (`auto`, or no value)         | no provider; in place, in the container's checkout                             | AgentHarborFS, interpose; working copy a CoW branch |
| `disable`                                       | no provider and no snapshot of any kind; in place                              | as on a host                                        |
| `agentharborfs` or `agentharborfs-interpose`    | AgentHarborFS, interpose; as requested (default: CoW branch)                   | AgentHarborFS, interpose                            |
| `agentharborfs-fuse`, `btrfs`, `zfs`, `git`     | exactly that provider (§ Error semantics: it fails rather than being replaced) | exactly that provider                               |
| no provider named, `--working-copy cow-overlay` | AgentHarborFS, interpose                                                       | AgentHarborFS, interpose                            |
| no provider named, `--working-copy worktree`    | Git                                                                            | Git                                                 |

For a session in a devcontainer, `--working-copy auto` resolves to `in-place`
when nothing is requested. The rule "isolated never falls back to in-place"
(§ 4) does not apply there, because the container is the isolation. An
explicit `--working-copy in-place|worktree|cow-overlay` is honoured as on a
host. The branch commands keep their own default working copy.

**The session workspace without a provider** is the checkout inside the
container. When `--sandbox` starts the container, that is the copy of the
session's starting point that Agent Harbor placed in the container's image. The
agent's changes land there directly, and the session's diff and result are
taken from it (`git diff` against the checkout's `HEAD`). An agent that wants
isolation inside such a session runs `ah branch create` from that checkout.

**A requested provider that cannot run fails the launch** with the provider's
notes. It never falls back to the raw checkout. Interpose in a devcontainer
runs without the FUSE branch view and is bound by
[AgentHarborFS-Persistence.md § The interpose transport](AgentHarborFS/AgentHarborFS-Persistence.md):
an operation the hooks do not reach (a static binary without the in-process
injector, a raw system call) is refused, and it never reaches the checkout.
When the AgentHarborFS daemon is not running in the container, `ah branch create`
fails with "the container's AgentHarborFS daemon is not running", together with
the reason the entrypoint recorded. It never falls back to Git.

### Inside a VM guest

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D10-a to D10-e of the G6 v5 draft,
as drafted).

A VM guest built from an Agent Harbor image declares itself with
`execution-environment = "vm-guest"`, which the image sets at system scope
(and as `AH_EXECUTION_ENVIRONMENT` in its services). Nothing else makes a VM
guest: a machine enrolled with `ah executor provision` follows the host rules,
whatever hypervisor it runs on. The images guarantee the guest OS's configured
provider
([Cloud-VM-Base-Images.md § 3.2](Cloud-VM-Base-Images.md#32-snapshot-provider-in-vm-guest-images)),
so in a VM guest:

| In a VM guest                                                      | Linux guest                                              | Windows guest         | macOS guest          |
| ------------------------------------------------------------------ | -------------------------------------------------------- | --------------------- | -------------------- |
| `auto`, or no value                                                | Btrfs or ZFS, whichever holds the path                   | AgentHarborFS, WinFsp | AgentHarborFS, FSKit |
| `agentharborfs`                                                    | AgentHarborFS, FUSE                                      | AgentHarborFS, WinFsp | AgentHarborFS, FSKit |
| `agentharborfs-interpose`                                          | AgentHarborFS, interpose (experimental; only when named) | same                  | same                 |
| `zfs`, `btrfs`, `git`, `agentharborfs-fuse`, `agentharborfs-fskit` | exactly that provider (§ Error semantics)                | same                  | same                 |
| `disable`                                                          | none; in place                                           | same                  | same                 |

`auto` applies to a session's own workspace (a CoW branch by default) and to
the branch commands alike. When `auto` finds the configured provider unusable
for the session's path, the launch fails. The error names each provider's notes
and states that the guest image does not meet Cloud-VM-Base-Images § 3.2. It
does not fall back to Git or to interpose; on macOS it does not downgrade from
FSKit to interpose as a macOS host does. A caller who wants to run in such a
guest anyway names `--fs-snapshots git` or `disable`. `ah health` in the guest
reports the environment, the marker, and every provider's notes.

### Error semantics

- Provider detection or selection failures MUST emit actionable errors (e.g., permission issues on mount points, missing datasets/subvolumes, unsupported filesystem). JSON output in CLI should include an `error` field.
- A provider scoring 0 means "unusable for this path". It MUST NOT be selected, not even when it is the only provider probed; selection fails with "No suitable provider found" instead.
- An explicitly requested provider (`--fs-snapshots <kind>`) that scores 0 MUST fail with that provider's capability notes. It MUST NOT be silently replaced by a different provider: a caller who asked whether ZFS works and is told "Git" has been given a wrong answer to the question they asked, and a caller who wanted CoW isolation would silently get a provider whose `supports_cow_overlay` is `false`.
- Commands that report on provider selection SHOULD surface the notes of every probed provider, not only the winner. `provider_for` returns just the winner, so a detected-but-unusable provider (e.g. a ZFS dataset outside the snapshots daemon's allowlist) is otherwise invisible and its fallback looks identical to the provider not existing. `probe_all_providers` exists for this.
- On macOS, when `--fs-snapshots auto` / `agentharborfs` cannot use FSKit it falls back to the interpose backend. This downgrade MUST NOT be silent: the AgentHarborFS capability note (surfaced via `probe_all_providers`, so `ah health` shows it) MUST name which condition is unmet — macOS older than 15.4, or macOS 15.4+ with the AgentHarborFS FSKit extension not registered — and, for the latter, the remedy (register the signed FSKit system extension). The branch-create path emits the same reason as a `warn` log. A detected-but-unusable FSKit is a detected-but-unusable provider in the sense of the previous bullet. A launch does not take the interpose backend: [Working copies of launches](CLI/snapshot.md#ah-branch) says what it does instead.

### Notes

- Selecting a provider (including `auto`) for workspace preparation does not
  turn on continuous snapshots; only a named provider, from `--fs-snapshots` or
  the `fs-snapshots` configuration key, does
  ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)).
- Snapshots are provider‑authoritative. The CLI does not duplicate snapshot metadata in SQLite; minimal references may be emitted as session events (see [State Persistence](State-Persistence.md)).
- Provider selection MUST NOT fall back to a copy‑based approach.
- In a VM guest, a bare `auto` or `agentharborfs` resolves by § Inside a VM
  guest: the guest OS's configured provider, never interpose. A process serving
  requests in a guest without the `vm-guest` marker (an enrolled host) resolves
  by the host rules of § 3.
  <!-- Replaces the bullet of 85445786f4a2 ("Linux and Windows guests resolve to interpose"); approved by Zahary Karadjov, 2026-11-21 (G6 v5). -->

### References

- See implementation in `crates/ah-fs-snapshots/`; the providers are its modules `zfs.rs`, `btrfs.rs` and `agentharborfs.rs`.
- See CLI behavior in `ah health` and `ah agent fs status` sections of [CLI.md](CLI.md).
