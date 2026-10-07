# `ah session show` reports the live checkout for a session launched into a branch, and `diff` is empty

|             |                                                                      |
| ----------- | -------------------------------------------------------------------- |
| Status      | in-progress (branch `claude/session-cli-fixes`)                      |
| Recorded    | 2026-10-07                                                           |
| Observed in | agent-harbor @ 038405d69                                             |
| Area        | `crates/ah-cli/src/review_detach.rs`, `crates/ah-cli/src/review_session.rs` |

## Observed

A session launched with `--branch` into a git-worktree branch
(`exec_path` `/home/zahary/.cache/ah/git-worktrees/ah_54611_…_main`) edited
`greet.py` there; the live checkout was untouched. Yet:

```text
$ ah session show aa45f625-8dd1-45fe-b30d-3dbd0877db66
Status:    completed
Workspace: …/scratchpad/demo (provider: in_place)
$ ah session diff aa45f625-…       # empty
$ ah session files aa45f625-…      # empty
```

`git -C <branch exec_path> status --short` showed ` M greet.py`.

## Expected

`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Security":

> Providers must not mutate the original working copy in `CowOverlay` or
> `Worktree` modes. In `InPlace` mode mutation is explicit and expected

A session that reports `in_place` on the live checkout tells the caller its
work landed in the original working copy — the opposite of what happened. And
`ah session diff` ("What it changed" in the agentic guide's table) must show the
change the session made.

## Evidence

The detaching launcher registers the session with
`workspace_path = repo_root` (`--cwd` or the current directory) and a runtime
config with no `workspace`, so the REST projection falls back to
`snapshot_provider: "in_place"`, `mount_path: workspace_path`
(`record_to_internal_session`). `local_session_diff` then runs `git diff HEAD`
in that path — the untouched checkout.

## Related

- `issues/2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on.md`
