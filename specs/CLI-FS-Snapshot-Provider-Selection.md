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
- AgentHarborFS provider: Linux (FUSE), macOS 15.4+ (FSKit; FUSE-T
  fallback) and Windows (WinFsp). It wraps the cross-platform FsCore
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
  | macOS (no FSKit)                     | 70 (FUSE-T, otherwise interpose; experimental)            | 10        | AgentHarborFS                            |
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

### Error semantics

- Provider detection or selection failures MUST emit actionable errors (e.g., permission issues on mount points, missing datasets/subvolumes, unsupported filesystem). JSON output in CLI should include an `error` field.
- A provider scoring 0 means "unusable for this path". It MUST NOT be selected, not even when it is the only provider probed; selection fails with "No suitable provider found" instead.
- An explicitly requested provider (`--fs-snapshots <kind>`) that scores 0 MUST fail with that provider's capability notes. It MUST NOT be silently replaced by a different provider: a caller who asked whether ZFS works and is told "Git" has been given a wrong answer to the question they asked, and a caller who wanted CoW isolation would silently get a provider whose `supports_cow_overlay` is `false`.
- Commands that report on provider selection SHOULD surface the notes of every probed provider, not only the winner. `provider_for` returns just the winner, so a detected-but-unusable provider (e.g. a ZFS dataset outside the snapshots daemon's allowlist) is otherwise invisible and its fallback looks identical to the provider not existing. `probe_all_providers` exists for this.
- On macOS, when `--fs-snapshots auto` / `agentharborfs` cannot use FSKit it falls back to the interpose backend. This downgrade MUST NOT be silent: the AgentHarborFS capability note (surfaced via `probe_all_providers`, so `ah health` shows it) MUST name which condition is unmet — macOS older than 15.4, or macOS 15.4+ with the AgentHarborFS FSKit extension not registered — and, for the latter, the remedy (register the signed FSKit system extension). The branch-create path emits the same reason as a `warn` log. A detected-but-unusable FSKit is a detected-but-unusable provider in the sense of the previous bullet.

### Notes

- Selecting a provider (including `auto`) for workspace preparation does not
  turn on continuous snapshots; only a named provider, from `--fs-snapshots` or
  the `fs-snapshots` configuration key, does
  ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in)).
- Snapshots are provider‑authoritative. The CLI does not duplicate snapshot metadata in SQLite; minimal references may be emitted as session events (see [State Persistence](State-Persistence.md)).
- Provider selection MUST NOT fall back to a copy‑based approach.
- In-VM (guest) resolution of a bare `auto` / `agentharborfs` request follows the **guest** OS and matches the host default for that OS. A macOS guest defers to the provider's `Auto` resolution — FSKit on macOS 15.4+, interpose otherwise — exactly as the host `--fs-snapshots auto` path does, so the in-VM default does not silently diverge from the host default on a macOS target. Linux and Windows guests resolve to interpose, because their VM/devcontainer bases expose an `agentharborfs-daemon` interpose socket at boot rather than a pre-mounted FUSE/FSKit workspace (`crates/ah-cli/src/server/in_vm_local_services.rs`, `parse_agentharborfs_request` / `in_vm_default_agentharborfs_mode`).

### References

- See implementation in `crates/ah-fs-snapshots/`; the providers are its modules `zfs.rs`, `btrfs.rs` and `agentharborfs.rs`.
- See CLI behavior in `ah health` and `ah agent fs status` sections of [CLI.md](CLI.md).
