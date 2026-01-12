# WorkspaceBench: CoW vs Git Worktrees — Plan

1. Define benchmark matrix + metrics (this spec).
2. Implement `workspace_bench` runner:
   - Create N workspaces (AH provider OR manual git worktree)
   - Run `cargo test` concurrently
   - Capture timestamps + disk usage + logs
3. Dry-run locally using Git provider / git worktrees.
4. Run the provider matrix on a host with AgentFS/ZFS/Btrfs enabled.
5. Split warm-start measurement: record prime separately from per-instance incremental deltas.
6. Summarize results in a short table + charts (optional).
