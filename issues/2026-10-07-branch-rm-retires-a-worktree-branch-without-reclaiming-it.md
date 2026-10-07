# `ah branch rm` retires a worktree branch without reclaiming its working copy

|             |                                                  |
| ----------- | ------------------------------------------------ |
| Status      | in-progress (branch `claude/session-cli-fixes`)  |
| Recorded    | 2026-10-07                                       |
| Observed in | agent-harbor @ 038405d69                         |
| Area        | `crates/ah-cli/src/rest_branch_cmd.rs` (`BranchRmArgs::run`) |

## Observed

For a branch made by `ah branch create --fs-snapshots git --working-copy worktree`:

```text
$ ah branch rm branch-2b9bca2d-f9b3-42f4-bfc5-98b31dd458cf < /dev/null; echo $?
Reap ALL resources owned by branch 'branch-2b9bca2d-…'? [y/N] Cancelled.
0
$ ah branch rm --yes branch-2b9bca2d-…; echo $?
No resources found for branch 'branch-2b9bca2d-…'.
0
$ ah branch list --json
{ "branches": [], "count": 0 }
$ ls /home/zahary/.cache/ah/git-worktrees/ah_54611_1791375545900159480_0_main
… still there, and still registered by `git worktree list`
$ ah branch delete branch-2b9bca2d-…
Error: branch 'demo-edit3 (branch-2b9bca2d-…)' was already deleted at 2026-10-07T12:23:23.765Z
```

The working copy is leaked, and `ah` no longer offers any way to reclaim it.
`ah branch delete` on a fresh worktree branch, by contrast, reaped it
(`[git] git:worktree:… — Destroyed`).

Also: the guide's cleanup snippet (`ah branch rm <branch>`) waits on a
confirmation the guide does not mention, and a cancelled `rm` exits 0, so a
script cannot tell "nothing was removed" from "removed".

## Expected

`specs/CLI/snapshot.md` § `delete`, which states the reclaim is the same one
`ah branch rm` runs:

> Either way the recorded working copy is retired only **after** the reclaim is
> confirmed, which is what makes the branch's `--name` reusable and makes a
> stale handle report "was deleted" rather than point at a directory that is
> gone.

and `specs/Task-Resource-Management.md` § 6: `ah branch rm` "reaps the
branch's resource closure via the providers". `specs/CLI/README.md` § "General
Exit Codes": non-zero when the requested operation did not happen.

## Evidence

`BranchRmArgs::run` reaps only ledger obligations (git worktrees record theirs
in the cleanup token, not the ledger — `specs/CLI/snapshot.md` § `list`), then
calls `tombstone_branch_workspace` unconditionally, under a comment that says
"The working copy is gone". `RestBranchDeleteArgs::run_local` has the
catalog-only reclaim `rm` lacks.
