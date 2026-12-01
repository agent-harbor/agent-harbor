<!-- cspell:disable -->

# Commits that waited for the `agents` push

Operator decision of 2026-11-29 (relayed by main-manager): no direct push to the `agents` branch of
agent-harbor or platform until the consolidated landing (land-queue3@agent-upgrades) reports its
landing SHA. Four campaign sessions finished under that hold. Their commits exist only in the clones
below, on the fleet hosts. Do not delete these directories.

When the landing SHA is reported: in each clone, `git fetch origin agents`, rebase or merge the
commits onto the new `origin/agents` (they are spec text and issue records, so conflicts are most
likely in the `issues/` directory), run the repository's pre-push gate, and push. Then clear the
row. The audit of these commits for gap records is `~/spec-review-run/reports/gap-audit-3.md`.

| Session | Host              | Clone                                                            | Ahead of origin | Commit SHAs (short)                                                         |
| ------- | ----------------- | ---------------------------------------------------------------- | --------------- | --------------------------------------------------------------------------- |
| r4ah1   | nixos-ci-bare-002 | `~/spec-review-filing/r4ah1/work/agent-harbor` (branch `r4ah1`)  | 7               | f33efb822, 7cc4241a8, 54fcef230, 367a673e6, 59244064d, b416646e1, 8b2b950d8 |
| r4ap1   | nixos-ci-bare-003 | `~/spec-review-filing/r4ap1/work/ah` (branch `agents`)           | 4               | 5912521ce, 10343e6d0, 2a6658390, 3170c71f2                                  |
| r4ap1   | nixos-ci-bare-003 | `~/spec-review-filing/r4ap1/work/platform` (branch `agents`)     | 6               | 2551eb0, 88aae34, a418add, 1f4ce71, d47a954, f39cbe2                        |
| y4ah8   | nixos-ci-bare-002 | `~/spec-review-filing/y4ah8/work/agent-harbor` (branch `agents`) | 4               | e19cdd613, 47e6a4a42, 2dc64359b, 4f60eb59e                                  |
| y4ap9   | nixos-ci-bare-001 | `~/spec-review-filing/y4ap9/work/platform` (branch `agents`)     | 7               | c53f461, a2d155c, 522532c, 468ae52, d2b082b, c0c04c7, c60da20               |

Open: the report of y4ah8 says "all five commits" are pending but lists four; check the clone. No campaign session is running
under the hold now. Earlier sessions (before the hold) landed their agent-harbor and platform commits
directly.

## Status 2026-11-29 21:15

The hold was lifted at about 20:40 (landing `be610611c7`). Landed so far:

- platform clones (direct fast-forward push): `r4ap1` platform at `c31c382034`; `y4ap9` platform at `7341c50`
  (13 commits).
- agent-harbor, through the landing queue (branch registered without `--manager`, because the hub knows no
  session named after the manager): `z4ah11` landed at `9ab40f784a`; `r4ap1` at `f76c11c001`; `z3ap33` too
  (see `experiment/landing-report-land2-b003.md`).
- `r4ah1` (7 commits, landing merge `fa2dfd3df`) and `y4ah8` (4 commits) landed through session `land2-b002`.

All 32 held commits are on `origin/agents`. The clones may be cleaned up.
