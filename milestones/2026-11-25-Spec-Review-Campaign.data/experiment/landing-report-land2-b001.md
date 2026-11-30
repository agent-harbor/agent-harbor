<!-- cspell:disable -->

# Landing report — land2-b001 (host nixos-ci-bare-001)

## z4ah11 — `~/spec-review-filing/z4ah11/work/ah`

- **Branch:** `campaign/spec-review-z4ah11` (the clone was checked out on `agents`, which pointed at
  the same commit 3863e1113; I switched to the campaign branch before pushing).
- **Pre-checks:** working tree clean. After `git fetch origin`, `origin/agents` was 825037185, the same
  commit the previous session merged, so no new merge was needed. That base was committed on
  2026-11-29 20:37 +0200, so it is under 24 h old.
- **Diff vs origin/agents:** docs only. That is 6 `issues/**/*.org` records and `specs/Scheduled-Tasks.md`
  (7 files, +385/−2).
- **Registration:** `land_queue.py register --store ~/spec-review-filing/z4ah11/work/.repro/records
--branch campaign/spec-review-z4ah11 --session nixos-ci-bare-001:confirm-land2-b001@spec-review
--host nixos-ci-bare-001 --hub macbook-2012`. It exited 0 and printed
  `registered agent-harbor campaign/spec-review-z4ah11 -> nixos-ci-bare-001:confirm-land2-b001@spec-review`.
  It also printed the expected warning: "the hub macbook-2012 knows no session … it is a tmux window
  on this host". No `--manager` and no `--unverified` were used.
- **Push:** `git push origin campaign/spec-review-z4ah11` ran the pre-push hook normally (no
  `--no-verify`), and repro check passed with OK.
- **Landing:** it landed with no bounces. `land-status` printed `landed 3863e1113c15 as 9ab40f784a5b at 2026-11-29T19:09:23Z`.
  The landing commit on agents is **9ab40f784a5bdbb175493d94754851ba4c3c8b6a**.
- **Now ancestors of origin/agents** (origin/agents tip at a2e4b1637 when checked):
  - c6e2c002f67c2269406507b09c0a5c9c2079fd28 docs(issues): record two spec contradictions and add round-3 evidence to four records
  - 21bd7b7628921ad71db2f80eaf76a00ee5903908 docs(specs): advance next_fire_at after a Forbid skip in the scheduler sketch
  - 3863e1113c1527589075b5e209411be31896d6fa (merge of origin/agents)
  - 9ab40f784a5bdbb175493d94754851ba4c3c8b6a (landing commit)

The clone was left in place. I did not use stash, clean or reset, and killed no processes.
