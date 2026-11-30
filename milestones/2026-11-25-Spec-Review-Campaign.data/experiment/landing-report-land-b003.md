<!-- cspell:disable -->

<!-- cspell:disable -->

# Landing report: land-b003 (nixos-ci-bare-003), 2026-11-29

Session handle: `nixos-ci-bare-003:confirm-land-b003@spec-review` (the tmux window of this session's pane, `%345`).
Manager handle as given: `m4:claude:b0913c73`.

## Summary

| Clone                                      | Branch                        | Result                                                            |
| ------------------------------------------ | ----------------------------- | ----------------------------------------------------------------- |
| `~/spec-review-filing/r4ap1/work/ah`       | `campaign/spec-review-r4ap1`  | BLOCKED: registration refused the manager handle                  |
| `~/spec-review-filing/z3ap33/work/ah`      | `campaign/spec-review-z3ap33` | BLOCKED: same refusal                                             |
| `~/spec-review-filing/r4ap1/work/platform` | `agents`                      | LANDED: `agents` is at `c31c382034ae0fbb03c6c5df5b2dfd2d8994d441` |

## agent-harbor: r4ap1 (`~/spec-review-filing/r4ap1/work/ah`)

- Pre-checks passed. The working tree was clean, and `origin/agents..HEAD` held exactly
  5912521ce, 10343e6d0, 2a6658390 and 3170c71f2. The diff touched only `issues/` (3 files) and
  `specs/Tenant-Data-Moves.md`.
- After `git fetch origin`, `origin/agents` was `825037185`, which contains the consolidated landing
  `be610611c7`. Merging it into local `agents` gave merge commit
  `abfac58179d6a3f793f91cac9c79a429c6291882` with no conflicts. The merge left the `platform`
  submodule pointer unchanged (`f1a507e2ad`), so no submodule re-sync was needed.
- I created the branch `campaign/spec-review-r4ap1` at `abfac5817`.
- **BLOCKED at registration.** The command was:
  `python3 scripts/land_queue.py register --store ~/ah/.repro/records --branch campaign/spec-review-r4ap1 --session nixos-ci-bare-003:confirm-land-b003@spec-review --hub macbook-2012 --manager m4:claude:b0913c73`
  It refused with this message:

  ```
  land-queue: the hub macbook-2012 knows no session nixos-ci-bare-003:confirm-land-b003@spec-review (the session); it is a tmux window on this host, so the queue's notices reach it only through its --remote-notify route (fleet-campaign send), not the hub
  land-queue: not registered: the hub macbook-2012 knows no session m4:claude:b0913c73 (the manager), so the queue's notices could not reach it. Give the handle `ah session show --server macbook-2012 <handle>` finds, or pass --unverified to register a session that does not exist yet.
  ```

  `ah session show --server macbook-2012 m4:claude:b0913c73` also returns "Session Not Found (HTTP 404)".
  As instructed, I did not use `--unverified`.

- The branch was **not pushed**, because an unregistered branch is not landed by the queue.
- SHAs now on origin: none of the 4 commits.
- `--store ~/ah/.repro/records` was needed because no record store sits above the clone. The
  clone also has no managed pre-push hook (`.git/hooks` holds only the git samples).

## agent-harbor: z3ap33 (`~/spec-review-filing/z3ap33/work/ah`)

- Pre-checks passed. The working tree was clean, and `origin/agents..HEAD` held exactly
  bf346be4e, 19c101d68 and 968467188. The diff touched only `issues/` (3 files).
- Merging `origin/agents` (`825037185`) gave merge commit
  `f104a8b690bb47a0b31de3c369db357e54ca0ef6` with no conflicts and no change to the submodule
  pointer.
- I created the branch `campaign/spec-review-z3ap33` at `f104a8b69`.
- **BLOCKED** by the same manager-handle refusal. The clone is a sparse checkout without
  `scripts/`, so registration runs from the r4ap1 clone's script with the same `--store`, and it
  meets the same unknown manager handle. The branch was not pushed.
- SHAs now on origin: none of the 3 commits.

## platform: r4ap1 (`~/spec-review-filing/r4ap1/work/platform`, branch `agents`)

- The diff touched only Markdown: `contracts/06-BAA.md`,
  `contracts/17-Schedule-H-Sectoral-Carve-outs.md`, and 4 files under `issues/`.
- First merge of `origin/agents` (`233939a`): `a2e6a6d`. The first `git push origin HEAD:agents`
  was rejected with "fetch first", because the remote had moved to `7341c50`. A second merge (only
  `issues/` and `specs/` came in, with no conflicts) was followed by a fast-forward push:
  `7341c50..c31c382 HEAD -> agents`.
- Landing commit on `agents`: `c31c382034ae0fbb03c6c5df5b2dfd2d8994d441`.
- SHAs now on origin (each is an ancestor of `origin/agents`):
  - 2551eb02d8e609b1ca6c75571cf40b6b7834fe0d
  - 88aae3409a383d79eb7e98b46bea8de6720481bc
  - a418addf3d90fe503e23284add2564d46756037d
  - 1f4ce710d762d195ac6bc4b87197f5658a2e7102
  - d47a95497ea0ed1dc4abb4b82f67274e3dea131d
  - f39cbe22986768eb80942822a17ea64c0b5518cd
- The clone has no installed pre-push hook, so the push ran no local hook. I did not use
  `--no-verify`.

## To unblock the agent-harbor branches

The manager needs to supply a handle the hub knows (one that `ah session show --server macbook-2012 <handle>`
resolves). Then rerun the register command above for both branches, and
`git push origin campaign/spec-review-<slug>` from each clone. Both branches are merged
with `origin/agents` as of `825037185`. If more than 24 h pass before the first landing (R3),
merge `origin/agents` again first.

The clones are left in place. Each clone's local `agents` branch and its `campaign/spec-review-<slug>`
branch point at the merge commit.
