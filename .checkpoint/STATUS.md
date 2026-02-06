# Checkpoint Status (2026-02-06)

## Goal
- Make the =ah-tui= dashboard a daily driver for managing 3–4 long-horizon agent tasks across repos (selectors, step-in/out, stop→clear lifecycle, smooth mouse/scroll/selection, safe default models).

## What’s confirmed working
- Test filesystem setup ran successfully: `scripts/create-test-filesystems.sh` (ZFS + Btrfs ready).
- Codex model ids with effort suffixes (e.g. `gpt-5.2-codex/xhigh`) are rejected for ChatGPT-account Codex sessions; base model ids work (reasoning effort should be passed via config, not the model id).
- Upstream fix already pushed on this branch: commit `639ef136` (ACP set_model support + model id normalization).

## Current blocker (must fix before going green)
- Failing test: `just test-rust-single agentfs_orphan_cleanup_on_restart`
  - Fails with: "mount did not become ready within 15s" after daemon restart.
  - Supporting evidence points to FUSE mount options including `allow_other`, which is rejected unless `/etc/fuse.conf` enables `user_allow_other` (currently commented out on this machine).

## Where to look
- Status tracker: `specs/Public/TUI-Dashboard-UX.status.org`
- MVP spec: `specs/Public/TUI-Dashboard-MVP.md`
- Latest failing harness logs: `logs/agentfs-sandbox-20260206-061256/`
  - `logs/agentfs-sandbox-20260206-061256/daemon-restart.log`
- Runtime evidence (root-owned): `/run/agentfs-fuse-runtime/agentfs-fuse-host.log`
- System config: `/etc/fuse.conf` (note `#user_allow_other`)

## Notes for the next agent
- Working tree has many modified files (mostly TUI snapshots/tests + AgentFS daemon/scripts); run `git status -sb` and decide whether to stash or commit in small chunks.
- Priority: make `agentfs_orphan_cleanup_on_restart` reliable without requiring system-wide FUSE config changes; then continue the Dashboard MVP matrix.

