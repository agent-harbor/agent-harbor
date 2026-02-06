# Ghostty Dashboard Arena (macOS) — Handoff

**Last Updated**: February 8, 2026  
**Branch**: `feat/ghostty-dashboard-arena-rebased`  
**Key fix**: `2093908f` (`fix(core): Route Ghostty dashboard launches through tmux`)  
**Base**: `origin/tui-linux-dashboard` @ `5d3eebd0`  
**Checks**: `just check`, `just lint-rust`, `just test-rust-package ah-core test_ghostty_maps_to_unsupported_environment`, `prek run` green

## Goal

On macOS **Ghostty**, starting an agent from the Agent Harbor dashboard should **not** spawn a new OS window.
Instead, the task should be created/managed from the dashboard workflow, and the operator can “step into” it
inside the same terminal context (tmux).

This branch is rebased on `tui-linux-dashboard` to inherit:

- Arena mode + the updated dashboard UX (logo/empty-space removal, denser grid layout, etc.).
- Recent fixes for tmux task launching (including the “old Codex/Claude doesn’t start” class of issues).

## What changed on this branch

### 1) Ghostty → tmux fallback (prevents OS window spawns)

We treat `TerminalEnvironment::Ghostty` as **unsupported** for auto task launches, which forces the
task manager init to fall back to tmux-based launching.

- Code: `crates/ah-core/src/task_manager_init.rs`
- Regression test: `test_ghostty_maps_to_unsupported_environment`

### 2) macOS pre-commit clippy no longer hard-fails on missing macFUSE

`prek` runs clippy with `--all-features`, which pulls in `agentfs-fuse-host`’s `fuser` dependency.
On macOS, that fails without macFUSE (`pkg-config fuse` missing).

Fix: if macFUSE isn’t detected via `pkg-config fuse >= 2.6.0`, the clippy hook excludes `agentfs-fuse-host`.

- Code: `nix/pre-commit.nix` (see `clippyBin`)

### 3) Make `agentfs-fuse-host` FUSE support opt-in

`agentfs-fuse-host` now compiles without FUSE by default; enable it explicitly when needed:

- Cargo: `crates/agentfs-fuse-host/Cargo.toml` (`fuse` feature gates `fuser`)
- Script updated to opt-in: `scripts/test-agentfs-cli-failure-injection.sh`

### 4) Dev QoL + hook-driven cleanup

- `Justfile`: adds `just test-rust-package <pkg>` for faster targeted runs.
- Several files were rustfmt/clippy-cleaned to satisfy `prek`’s `clippy --all-features -- -D warnings`.

## How to verify (macOS + Ghostty)

1. Start the dashboard:
   - `ah tui` (or the usual entrypoint you’ve been using).
2. Start an agent/task from the dashboard.
3. Confirm:
   - No new Ghostty window appears.
   - The task lands in tmux (shared tasks window/panes) and is reachable from the dashboard workflow (`F1` back).

If you want to validate the “Ghostty detection” path directly, add debug logging around terminal env detection in
`crates/ah-core/src/task_manager_init.rs` (temporarily), then remove before committing.

## Known follow-ups / open questions

- If we ever want **native Ghostty pane/tab spawning** (instead of tmux fallback), we’ll need a proper
  `ah-mux` backend (or a Ghostty CLI/API integration) with “split in existing window” semantics.
- If a machine _does_ have macFUSE installed, clippy will include `agentfs-fuse-host` again; ensure the
  `pkg-config` fuse version check matches the actual macFUSE installation on target machines.

## Key files

- `crates/ah-core/src/task_manager_init.rs`
- `nix/pre-commit.nix`
- `crates/agentfs-fuse-host/Cargo.toml`
- `scripts/test-agentfs-cli-failure-injection.sh`
- `Justfile`
