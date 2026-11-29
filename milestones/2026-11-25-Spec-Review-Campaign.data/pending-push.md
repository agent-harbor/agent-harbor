<!-- cspell:disable -->

# Commits waiting for the `agents` push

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

Open: the report of y4ah8 says "all five commits" are pending but lists four; check the clone. Still
running under the hold: z4ah11 and z3ap33 (agent-harbor and platform batches); add their clones here
when they report. Earlier sessions (before the hold) landed their agent-harbor and platform commits
directly.
