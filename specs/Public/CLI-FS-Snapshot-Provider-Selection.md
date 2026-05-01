## CLI Filesystem Snapshot Provider Selection

### Purpose

Defines how the AH CLI selects a filesystem snapshot provider for a repository/workspace path. This document consolidates the logic implemented in the `ah-fs-snapshots` crates for reference across CLI commands.

### Scope

Applies to commands that need to determine the snapshot provider for a path (e.g., `ah health`, `ah agent fs status`, sandbox preparation, and time‑travel operations).

### Inputs

- Target path (typically repository root)
- Platform capabilities (feature flags for providers)

### Providers (supported)

- ZFS provider (feature: `zfs`)
- Btrfs provider (feature: `btrfs`)
- AgentFS provider (future integration, when applicable)
- Git provider (shadow commits / in‑place capture semantics)

### Algorithm

1. Validate destination path

- Reject system directories (`/dev`, `/proc`, `/sys`, `/run`) and root (`/`).
- Ensure parent directories are creatable when preparing workspaces; fail early with descriptive errors.

2. Capability detection per provider

- For each enabled provider, call `detect_capabilities(path)` which returns:
  - `kind`: provider kind (Zfs|Btrfs|AgentFs|Git)
  - `score`: numeric score indicating suitability
  - `supports_cow_overlay`: whether CoW overlays are available
  - `provider_data`: provider-specific properties that were extracted from the detection procedure

3. Selection

- Choose the provider with the highest capability `score` among supported providers (ZFS, then Btrfs, then AgentFS, then Git when applicable). If no provider reports capabilities, return an error: "No suitable provider found".

4. Working copy strategy

- The selected provider integrates with the requested working copy mode. Available modes:
  - `isolated` (default): Guarantees source repo isolation. The provider tries CoW overlay first, falling back to worktree. Never falls back to in‑place.
  - `cow-overlay`: Explicit CoW overlay (provider‑specific: ZFS clone, btrfs snapshot, AgentFS branch).
  - `worktree`: Explicit git worktree or separate directory.
  - `in-place`: Execute directly in the original working copy (no isolation). Must be explicitly requested.
- Providers map unsupported modes to supported ones (e.g., Git maps `cow-overlay` and `isolated` to `worktree`). The CLI records the resolved `working_copy` and the selected `provider`.

### Error semantics

- Provider detection or selection failures MUST emit actionable errors (e.g., permission issues on mount points, missing datasets/subvolumes, unsupported filesystem). JSON output in CLI should include an `error` field.

### Notes

- Snapshots are provider‑authoritative. The CLI does not duplicate snapshot metadata in SQLite; minimal references may be emitted as session events (see [State Persistence](State-Persistence.md)).
- Provider selection MUST NOT fall back to a copy‑based approach.

### References

- See implementation in `crates/ah-fs-snapshots/` and provider crates (`ah-fs-snapshots-zfs`, `ah-fs-snapshots-btrfs`).
- See CLI behavior in `ah health` and `ah agent fs status` sections of [CLI.md](CLI.md).
