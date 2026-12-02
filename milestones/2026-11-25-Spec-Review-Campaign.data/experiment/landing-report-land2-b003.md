<!-- cspell:disable -->

<!-- cspell:disable -->

# Landing report: land2-b003 (nixos-ci-bare-003), 2026-11-29

Session handle: `nixos-ci-bare-003:confirm-land2-b003@spec-review`. This is the tmux window `#S:#W` with the host in front.
Registration ran without `--manager` and without `--unverified`. Record store: `--store ~/ah/.repro/records`.

## Summary

| Clone                                 | Branch                        | Registration | Landing commit on `agents`                 |
| ------------------------------------- | ----------------------------- | ------------ | ------------------------------------------ |
| `~/spec-review-filing/r4ap1/work/ah`  | `campaign/spec-review-r4ap1`  | registered   | `f76c11c001d5e3470c715eb3e881714b46b3ac71` |
| `~/spec-review-filing/z3ap33/work/ah` | `campaign/spec-review-z3ap33` | registered   | `dfa3d891f4c3710910dfe5c64fd8c8c412b2697e` |

Neither branch bounced. No push used `--no-verify`, and there was no force push and no rebase.

## r4ap1 (`campaign/spec-review-r4ap1`)

- Pre-checks: the working tree was clean. After `git fetch origin`, `origin/agents` was still `825037185`, which is an ancestor of the branch (`abfac5817`, merged earlier today). That base is less than 24 h old, so no new merge was needed.
- Docs-only check: the diff against `origin/agents` touches 3 files under `issues/` and `specs/Tenant-Data-Moves.md`.
- Registration result: `registered agent-harbor campaign/spec-review-r4ap1 -> nixos-ci-bare-003:confirm-land2-b003@spec-review`. It printed the expected warning that the hub macbook-2012 knows no such session (the handle is a tmux window on this host). It also printed two more warnings:
  - the clone has no managed pre-push hook, so the push ran no local check;
  - `reprobuild-llm-agent-packages` is missing beside the clone.
- I pushed `abfac5817`. Queue status: `landed abfac58179d6 as f76c11c001d5 at 2026-11-29T19:09:23Z`.
- SHAs now ancestors of `origin/agents`:
  - 5912521ce929e5900089ca2cb443197cc05226c2
  - 10343e6d0a8186a28b0fdcf0053550f3860d3ec0
  - 2a6658390a5d4709f2e09b0b8285277dad2a60c8
  - 3170c71f2f508f941800d89d38fea95a6c17a178
  - abfac58179d6a3f793f91cac9c79a429c6291882 (merge)

## z3ap33 (`campaign/spec-review-z3ap33`)

- Pre-checks: the working tree was clean. After r4ap1 landed, `origin/agents` had moved to `a2e4b1637`. I checked out the branch and merged `origin/agents` into it, which gave merge commit `63aea52848136dd3ebbd2fc38bc803554c01d59c` with no conflicts.
- Docs-only check: the diff against `origin/agents` touches only 3 files under `issues/`.
- Registration: the clone is a sparse checkout without `scripts/`, so I ran the r4ap1 clone's `land_queue.py` from inside the z3ap33 clone. Result: `registered agent-harbor campaign/spec-review-z3ap33 -> nixos-ci-bare-003:confirm-land2-b003@spec-review`. It printed the same expected hub warning and the same two warnings (no pre-push hook, missing `reprobuild-llm-agent-packages`).
- I pushed `63aea5284`. Queue status: `landed 63aea5284813 as dfa3d891f4c3 at 2026-11-29T19:12:24Z`.
- SHAs now ancestors of `origin/agents`:
  - bf346be4e855bb7c421b1194a09a7f5608d49310
  - 19c101d680ec116fce01ab6326b2495707919863
  - 9684671886d36c0371e3c44b79692008c75d7d6e
  - f104a8b690bb47a0b31de3c369db357e54ca0ef6 (merge from the earlier session)
  - 63aea52848136dd3ebbd2fc38bc803554c01d59c (merge)

## Notes

- Neither clone has a managed pre-push hook, so their pushes ran no local check. I did not run `repro hooks ensure`, because the task did not ask for it.
- The pending-push table in `~/spec-review-filing/pending-push.md` can now clear its r4ap1 agent-harbor row. Its r4ap1 platform row already landed in the earlier session (`c31c382`). I did not edit that file.
- Both clones are left in place. The z3ap33 clone is now on its branch `campaign/spec-review-z3ap33`, no longer on `agents`.
