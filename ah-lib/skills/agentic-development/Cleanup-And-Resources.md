# Cleanup and Resources

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

Cheap is not free. A branch holds real disk, and nothing releases it on its own. A
long campaign that forks freely and never releases accumulates workspaces nobody will
reclaim: fork without hesitation, clean up on the way out.

## Releasing what you created

A session you started empty waits for its next prompt indefinitely and keeps its
branch's workspace in use. Stop it before deleting the branch; a delete refused
because the workspace "is busy" means exactly this.

```sh
ah session stop <session>        # end a conversation you are finished with
ah branch list --json            # what you are holding
ah branch delete <branch>        # release one: worktree, clone or subvolume, by id or --name
```

`ah branch rm <branch>` does the same reclaim behind a `[y/N]` confirmation. From a
shell with no terminal on stdin the prompt is answered with nothing, so an
unconfirmed `rm` removes nothing and exits non-zero: pass `--yes`, or use `delete`.

## Resources outlive the command

Workspace providers allocate real substrate — ZFS snapshot plus clone, worktrees,
mounts. Teardown is best-effort on exit and can be interrupted partway. When a run's
report says `resources kept` or `resources held`
([Observing Runs](Observing-Runs.md#the-report-is-the-retrieval-interface)), or after
any run you interrupted, check for leftovers and prefer the reaping commands over
hand-destroying substrate:

- An interrupted teardown leaves its intent `terminating`, never falsely
  `terminated`, so it stays discoverable rather than leaking silently.
- `ah branch resources` lists resource-owning branches; `ah branch rm --yes <branch>`
  or `ah branch delete <branch>` reaps a branch's closure, children before parents —
  including a git worktree or Btrfs subvolume, whose obligation is its cleanup token
  rather than a ledger row.
- `ah gc zfs-snapshots` previews by default and honours a creation-age guard. An
  active lease protects a live worker's workspace even at `--min-age-hours 0`.
  `ah gc resources` does the same for the non-ZFS providers (FSKit attachments, FUSE
  mounts, devcontainers).
- `ah review cleanup` / `ah review cleanup-orphans` sweep reviewer workspaces and
  branches from a run manifest.

## Never launch into the developer's multiplexer

`ah` fans panes out on its own tmux server (socket `agent-harbor`, override
`AH_TMUX_SOCKET`). If you start tmux yourself, use a private socket.

Do not set tmux's size options to make room for panes: on tmux 3.6a,
`set-option -g default-size` or `-g window-size` against a server with no attached
client terminates the server and every session on it. Pass geometry at creation
(`new-session -x … -y …`), which `ah-mux` does by default.
